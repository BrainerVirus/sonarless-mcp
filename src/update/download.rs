//! Fetches and verifies release binaries.
//!
//! Trust chain: the release's checksums file must carry a Sigstore keyless
//! signature by this repository's release workflow (signature.rs); the archive
//! must match its SHA-256 in that file. Only then is the binary extracted. Any
//! failed check refuses the upgrade.
//!
//! Each file is fetched from its release download URL; a transient failure
//! (transport error, HTTP 5xx or 429) is retried with backoff. If that URL still
//! fails, or answers another HTTP error, the file is fetched once more through
//! the GitHub REST API (the asset's API URL with Accept:
//! application/octet-stream), with the same retries. GitHub's download CDN can
//! serve an edge-cached error for one asset while the API serves it fine. The
//! same checks run on the bytes either way.
//!
//! A release `via_web` (the API was rate-limited) is fetched from its release
//! download URLs only, and a missing signature bundle there counts as none: the
//! same checks then refuse or allow it.
use super::Error;
use super::archive::{BUNDLE, CHECKSUMS, archive_name, check_sha256, expected_sha256, extract_binary};
use super::http::{Ask, Http, HttpError, Token, read_body};
use super::release::{Asset, Release};
use super::signature::Verifier;
use crate::sonar::Log;
use std::time::Duration;

const MAX_SMALL_FILE: u64 = 1 << 20;
const MAX_ARCHIVE: u64 = 300 << 20;

/// The waits between attempts at one URL: 3 attempts, about 3 s of waiting.
const RETRY_DELAYS: [Duration; 2] = if cfg!(test) {
    [Duration::ZERO; 2]
} else {
    [Duration::from_secs(1), Duration::from_secs(2)]
};

pub(super) struct Downloader<'a> {
    pub http: &'a Http,
    /// The GitHub REST API root, the only place the token goes.
    pub api_url: &'a str,
    pub token: &'a Token,
    pub verifier: &'a Verifier,
    pub os: &'a str,
    pub arch: &'a str,
    /// Told each time a file came through the API fallback.
    pub log: &'a Log,
}

/// A verified binary.
#[derive(Debug)]
pub(super) struct Binary {
    pub data: Vec<u8>,
    /// Its release has no signature: only the checksum was checked.
    pub unsigned: bool,
}

enum FetchError {
    /// Failed at the transport or HTTP level: a retry or the fallback may cure it.
    Http {
        message: String,
        transient: bool,
        status: Option<u16>,
    },
    /// A refusal or an oversized file.
    Final(Error),
}

impl From<FetchError> for Error {
    fn from(e: FetchError) -> Self {
        match e {
            FetchError::Http { message, .. } => Self::Other(message),
            FetchError::Final(e) => e,
        }
    }
}

impl Downloader<'_> {
    /// The sonarless-mcp executable of a release, after checking the signature of
    /// the checksums file and the archive's checksum.
    ///
    /// `allow_unsigned` accepts a release that has no signature bundle at all, on
    /// its checksum alone (the caller decides when that is allowed); a bundle
    /// that is present must always verify.
    pub fn binary(&self, rel: &Release, allow_unsigned: bool) -> Result<Binary, Error> {
        let tag = &rel.tag;
        let name = archive_name(self.os, self.arch);
        let archive = rel.asset(&name).ok_or_else(|| {
            Error::Other(format!(
                "release {tag} has no build for {}/{} ({name})",
                self.os, self.arch
            ))
        })?;
        let checksums = rel
            .asset(CHECKSUMS)
            .ok_or_else(|| Error::refused(format!("release {tag} has no checksums file")))?;
        let bundle = rel.asset(BUNDLE);
        let unsigned = || Error::Unsigned(format!("{tag} has no signature ({BUNDLE})"));
        if bundle.is_none() && !allow_unsigned {
            return Err(unsigned());
        }

        let sums = self.fetch(rel, &checksums, MAX_SMALL_FILE)?;
        let signature = match bundle.map(|b| self.fetch(rel, &b, MAX_SMALL_FILE)) {
            Some(Err(FetchError::Http { status: Some(404), .. })) if rel.via_web() => None,
            other => other.transpose()?,
        };
        match &signature {
            Some(signature) => self
                .verifier
                .verify(signature, &sums)
                .map_err(|e| Error::refused(format!("{CHECKSUMS}: signature verification failed: {e}")))?,
            None if allow_unsigned => {}
            None => return Err(unsigned()),
        }
        let want = expected_sha256(&sums, &name).map_err(Error::refused)?;
        let data = self.fetch(rel, &archive, MAX_ARCHIVE)?;
        check_sha256(&data, &want).map_err(|e| Error::refused(format!("{name}: {e}")))?;
        Ok(Binary {
            data: extract_binary(&data, &name).map_err(Error::refused)?,
            unsigned: signature.is_none(),
        })
    }

    /// Fetches a file, falling back to the GitHub API when the download URL
    /// fails.
    fn fetch(&self, rel: &Release, asset: &Asset, limit: u64) -> Result<Vec<u8>, FetchError> {
        let name = &asset.name;
        let direct = Ask {
            url: &asset.url,
            accept: "",
            token: None,
        };
        let (message, status) = match self.get_retrying(name, &direct, limit) {
            Err(FetchError::Http { message, status, .. }) => (message, status),
            done => return done,
        };
        if rel.via_web() || asset.api_url.is_empty() || self.http.expired() {
            return Err(FetchError::Http {
                message,
                transient: false,
                status,
            });
        }
        let api = Ask {
            url: &asset.api_url,
            accept: "application/octet-stream",
            token: Some((self.api_url, self.token)),
        };
        match self.get_retrying(name, &api, limit) {
            Ok(data) => {
                (self.log)(&format!("{message}; downloaded {name} through the GitHub API instead"));
                Ok(data)
            }
            Err(FetchError::Http { message: api, .. }) => Err(FetchError::Final(Error::Other(format!(
                "{message}; GitHub API fallback: {api}"
            )))),
            refused => refused,
        }
    }

    fn get_retrying(&self, name: &str, ask: &Ask, limit: u64) -> Result<Vec<u8>, FetchError> {
        let mut delays = RETRY_DELAYS.iter();
        loop {
            match self.get(name, ask, limit) {
                Err(FetchError::Http {
                    message,
                    transient: true,
                    status,
                }) => match delays.next().filter(|_| !self.http.expired()) {
                    Some(delay) => std::thread::sleep(*delay),
                    None => {
                        let attempts = RETRY_DELAYS.len() + 1 - delays.len();
                        return Err(FetchError::Http {
                            message: format!("{message} ({attempts} attempts)"),
                            transient: false,
                            status,
                        });
                    }
                },
                done => return done,
            }
        }
    }

    fn get(&self, name: &str, ask: &Ask, limit: u64) -> Result<Vec<u8>, FetchError> {
        let failed = |e: &dyn std::fmt::Display| FetchError::Http {
            message: format!("downloading {name}: {e}"),
            transient: true,
            status: None,
        };
        let resp = self.http.get(ask).map_err(|e| match e {
            HttpError::OffHttps { redirected } => FetchError::Final(Error::refused(if redirected {
                format!("{name} was redirected off https")
            } else {
                format!("{name} is not served over https")
            })),
            HttpError::Failed(e) => failed(&e),
        })?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(FetchError::Http {
                message: format!("downloading {name} from {}: HTTP {status}", ask.url),
                transient: status >= 500 || status == 429,
                status: Some(status),
            });
        }
        read_body(resp, limit)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| FetchError::Final(Error::Other(format!("downloading {name}: larger than {limit} bytes"))))
    }
}

//! Checks a release's Sigstore signature: its checksums file must be signed
//! keyless by this repository's release workflow. Nothing here can be turned
//! off, and any failure is an error.
use sigstore_trust_root::{TrustedRoot, TufConfig};
use sigstore_types::{Bundle, SignatureContent};
use sigstore_verify::{IdentityMatcher, VerificationPolicy};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// This repository's release workflow on GitHub Actions. semantic-release cuts a
/// version from a push to main (not from a tag push), so the workflow runs, and
/// signs, as refs/heads/main.
const RELEASE_IDENTITY: &str =
    "https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/release.yml@refs/heads/main";
const RELEASE_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// Bounds fetching the trusted root.
const TUF_LIMIT: Duration = Duration::from_secs(5 * 60);

#[cfg(test)]
type Verify = fn(&[u8], &[u8]) -> Result<(), String>;

/// Checks release signatures.
pub struct Verifier {
    /// Where Sigstore's TUF metadata is cached, so key rotations reach
    /// sonarless-mcp without a new release. Not Go's `sigstore-tuf`: the two
    /// libraries lay their caches out differently.
    tuf_cache: PathBuf,
    #[cfg(test)]
    fake: Option<Verify>,
}

impl Verifier {
    pub fn new(cache_dir: &Path) -> Self {
        Self {
            tuf_cache: cache_dir.join("sigstore-tuf-rs"),
            #[cfg(test)]
            fake: None,
        }
    }

    #[cfg(test)]
    pub fn fake(verify: Verify) -> Self {
        Self {
            fake: Some(verify),
            ..Self::new(Path::new(""))
        }
    }

    /// Checks that `bundle` is the release workflow's signature of `artifact`.
    pub fn verify(&self, bundle: &[u8], artifact: &[u8]) -> Result<(), String> {
        #[cfg(test)]
        if let Some(verify) = self.fake {
            return verify(bundle, artifact);
        }
        verify_bundle(bundle, artifact, &self.trusted_root()?, RELEASE_IDENTITY)
    }

    /// Sigstore's public-good trusted root (Fulcio CAs, Rekor logs, CT logs,
    /// timestamp authorities), fetched and verified through its TUF repository
    /// from the TUF root built into this binary.
    fn trusted_root(&self) -> Result<TrustedRoot, String> {
        let failed = |e: &dyn std::fmt::Display| {
            format!(
                "cannot fetch the Sigstore trusted root from its TUF repository \
                 (https://tuf-repo-cdn.sigstore.dev); behind a proxy, set HTTPS_PROXY: {e}"
            )
        };
        crate::files::create_dir(&self.tuf_cache).map_err(|e| failed(&e))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| failed(&e))?;
        let config = TufConfig::production().with_cache_dir(self.tuf_cache.clone());
        let root = runtime.block_on(async { tokio::time::timeout(TUF_LIMIT, TrustedRoot::from_tuf(config)).await });
        // A name lookup still running must not hold the upgrade.
        runtime.shutdown_background();
        root.map_err(|e| failed(&e))?.map_err(|e| failed(&e))
    }
}

/// Checks that the bundle (as `cosign sign-blob --bundle` writes it) is a keyless
/// signature of `artifact` by `identity`: the certificate chains to a trusted
/// Fulcio CA at a time attested by the transparency log, carries a valid SCT,
/// names the identity, and its key signed the artifact's SHA-256.
fn verify_bundle(bundle: &[u8], artifact: &[u8], root: &TrustedRoot, identity: &str) -> Result<(), String> {
    let bundle: Bundle = serde_json::from_slice(bundle).map_err(|e| format!("invalid bundle: {e}"))?;
    match &bundle.content {
        SignatureContent::MessageSignature(m) if m.message_digest.is_some() => {}
        _ => return Err("invalid bundle: no message digest".into()),
    }
    let policy = VerificationPolicy::new(IdentityMatcher::Uri(identity.into()), RELEASE_ISSUER);
    let result = sigstore_verify::Verifier::new(root)
        .and_then(|v| v.verify(artifact, &bundle, &policy))
        .map_err(|e| e.to_string())?;
    let complete = result.certificate_verified()
        && result.sct_verified()
        && result.tlog_verified()
        && result.identity_policy_checked();
    complete.then_some(()).ok_or_else(|| "not every check ran".into())
}

#[cfg(test)]
mod tests {
    //! The v0.19.0 release's real checksums.txt and the bundle the release
    //! workflow made for it, verified offline against a snapshot of Sigstore's
    //! public-good trusted root.
    use super::*;
    use serde_json::{Value, json};

    const CHECKSUMS: &[u8] = include_bytes!("testdata/v0.19.0/checksums.txt");
    const BUNDLE: &[u8] = include_bytes!("testdata/v0.19.0/checksums.txt.sigstore.json");
    const ROOT: &str = include_str!("testdata/v0.19.0/trusted_root.json");

    fn verify(bundle: &[u8], artifact: &[u8], identity: &str) -> Result<(), String> {
        verify_bundle(bundle, artifact, &TrustedRoot::from_json(ROOT).unwrap(), identity)
    }

    fn changed(change: impl FnOnce(&mut Value)) -> Vec<u8> {
        let mut b: Value = serde_json::from_slice(BUNDLE).unwrap();
        change(&mut b);
        serde_json::to_vec(&b).unwrap()
    }

    #[test]
    fn the_release_workflows_signature_verifies() {
        verify(BUNDLE, CHECKSUMS, RELEASE_IDENTITY).unwrap();
        verify(&changed(|_| {}), CHECKSUMS, RELEASE_IDENTITY).unwrap();
    }

    #[test]
    fn a_changed_checksums_file_is_refused() {
        let text = std::str::from_utf8(CHECKSUMS).unwrap();
        let tampered = text.replacen("linux_amd64", "linux_arm64", 1);
        assert_ne!(tampered, text);
        verify(BUNDLE, tampered.as_bytes(), RELEASE_IDENTITY).unwrap_err();
    }

    #[test]
    fn another_identity_is_refused() {
        for identity in [
            "https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/release.yml@refs/tags/v0.19.0",
            "https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/ci.yml@refs/heads/main",
            "",
        ] {
            verify(BUNDLE, CHECKSUMS, identity).unwrap_err();
        }
    }

    #[test]
    fn an_incomplete_bundle_is_refused() {
        for (what, bundle) in [
            ("not JSON", b"not json".to_vec()),
            (
                "no digest",
                changed(|b| drop(b["messageSignature"].as_object_mut().unwrap().remove("messageDigest"))),
            ),
            (
                "no log entry",
                changed(|b| b["verificationMaterial"]["tlogEntries"] = json!([])),
            ),
            (
                "no certificate",
                changed(|b| drop(b["verificationMaterial"].as_object_mut().unwrap().remove("certificate"))),
            ),
            (
                "another signature",
                changed(|b| b["messageSignature"]["signature"] = json!("AAAA")),
            ),
        ] {
            assert!(verify(&bundle, CHECKSUMS, RELEASE_IDENTITY).is_err(), "{what}");
        }
    }

    #[test]
    fn an_empty_trusted_root_trusts_nothing() {
        let mut root: Value = serde_json::from_str(ROOT).unwrap();
        for authority in ["certificateAuthorities", "ctlogs", "tlogs"] {
            let all = std::mem::replace(&mut root[authority], json!([]));
            let without = TrustedRoot::from_json(&root.to_string()).unwrap();
            assert!(
                verify_bundle(BUNDLE, CHECKSUMS, &without, RELEASE_IDENTITY).is_err(),
                "without {authority}"
            );
            root[authority] = all;
        }
    }
}

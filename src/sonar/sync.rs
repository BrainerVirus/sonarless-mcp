//! Makes the local server judge a project like a remote one.
use super::Client;
use crate::files;
use anyhow::{Context, Result, anyhow, bail};
use regex_lite::Regex;
use serde::Deserialize;
use serde_json::Value;

/// What `sync_project` changed on the local server.
#[derive(Debug, Default)]
pub struct Report {
    /// The local gate the project now uses.
    pub gate: Option<String>,
    /// Conditions the local server couldn't take (e.g. plugin metrics).
    pub gate_skipped: Vec<String>,
    /// "lang: local profile name" assigned to the project.
    pub profiles: Vec<String>,
    /// "lang: reason": profiles that couldn't be copied.
    pub profiles_skipped: Vec<String>,
    /// Languages already identical (same built-in profile and version).
    pub profiles_same: Vec<String>,
    /// "lang: N rules not available locally".
    pub rule_failures: Vec<String>,
    /// The new-code definition copied, unless left as is.
    pub new_code: Option<String>,
    pub remote_version: String,
    pub local_version: String,
}

/// The two servers, and the project's key on each (they differ when the remote
/// knows the project under another key).
pub struct Pair<'a> {
    pub remote: &'a Client,
    pub local: &'a Client,
    pub remote_key: &'a str,
    pub local_key: &'a str,
    /// Copies are named "<prefix>: <remote name>", so nothing local or built-in
    /// is overwritten.
    pub prefix: &'a str,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Named {
    name: String,
}

/// Copies the remote's quality gate, the quality profiles (rule sets) the project
/// uses, and its new-code definition. The report always says what was applied,
/// also next to an error.
pub fn sync_project(p: &Pair, project_name: &str) -> (Report, Result<()>) {
    let mut rep = Report {
        remote_version: p.remote.version().unwrap_or_default(),
        local_version: p.local.version().unwrap_or_default(),
        ..Report::default()
    };
    if let Err(e) = p.remote.check("/api/components/show", &[("component", p.remote_key)]) {
        return (
            rep,
            Err(anyhow!(
                "project {:?} not found on the remote server: {e}",
                p.remote_key
            )),
        );
    }
    if let Err(e) = p.local.ensure_project(p.local_key, project_name) {
        return (rep, Err(anyhow!("create {:?} locally: {e}", p.local_key)));
    }
    // Each part is independent: one failing doesn't stop the others.
    let mut errs = vec![];
    let mut note = |what: &str, r: Result<()>| errs.extend(r.err().map(|e| format!("{what}: {e:#}")));
    note("quality gate", p.sync_gate(&mut rep));
    note("quality profiles", p.sync_profiles(&mut rep));
    note("new code definition", p.sync_new_code(&mut rep));
    let result = if errs.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(errs.join("\n")))
    };
    (rep, result)
}

impl Pair<'_> {
    fn sync_gate(&self, rep: &mut Report) -> Result<()> {
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct ByProject {
            quality_gate: Named,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Gate {
            name: String,
            conditions: Vec<Condition>,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Condition {
            id: Value, // a string on current servers, a number on old ones
            metric: String,
            op: String,
            error: String,
        }
        let used: ByProject = self
            .remote
            .get("/api/qualitygates/get_by_project", &[("project", self.remote_key)])?;
        let src: Gate = self
            .remote
            .get("/api/qualitygates/show", &[("name", &used.quality_gate.name)])?;
        let name = format!("{}: {}", self.prefix, src.name);
        let show = || self.local.get::<Gate>("/api/qualitygates/show", &[("name", &name)]);
        let dst = match show() {
            Ok(gate) => gate,
            Err(_) => {
                self.local.post("/api/qualitygates/create", &[("name", &name)])?;
                // New gates come with default conditions; read them back so they
                // are replaced like any others.
                show().unwrap_or_default()
            }
        };
        // Replace the conditions so the copy matches the remote exactly.
        for c in dst.conditions {
            let id = c.id.as_str().map_or_else(|| c.id.to_string(), Into::into);
            self.local.post("/api/qualitygates/delete_condition", &[("id", &id)])?;
        }
        for c in src.conditions {
            let form = [
                ("gateName", name.as_str()),
                ("metric", &c.metric),
                ("op", &c.op),
                ("error", &c.error),
            ];
            if let Err(e) = self.local.post("/api/qualitygates/create_condition", &form) {
                rep.gate_skipped
                    .push(format!("{} {} {} ({e})", c.metric, c.op, c.error));
            }
        }
        self.local.post(
            "/api/qualitygates/select",
            &[("gateName", &name), ("projectKey", self.local_key)],
        )?;
        rep.gate = Some(name);
        Ok(())
    }

    fn sync_profiles(&self, rep: &mut Report) -> Result<()> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Profiles {
            profiles: Vec<Profile>,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Languages {
            languages: Vec<Language>,
        }
        #[derive(Deserialize)]
        struct Language {
            key: String,
        }
        let of = |c: &Client, key| c.get::<Profiles>("/api/qualityprofiles/search", &[("project", key)]);
        let remote = of(self.remote, self.remote_key)?.profiles;
        let local = of(self.local, self.local_key)?.profiles;
        let languages = self
            .local
            .get::<Languages>("/api/languages/list", &[("ps", "0")])
            .unwrap_or_default()
            .languages;
        let same_version = !rep.remote_version.is_empty() && rep.remote_version == rep.local_version;
        for p in remote {
            if !languages.is_empty() && !languages.iter().any(|l| l.key == p.language) {
                rep.profiles_skipped.push(format!(
                    "{}: language not available on the local server (edition/plugin)",
                    p.language
                ));
                continue;
            }
            // A built-in profile is identical on servers of the same version.
            let twin = local.iter().rfind(|l| l.language == p.language);
            if p.is_built_in && same_version && twin.is_some_and(|l| l.is_built_in && l.name == p.name) {
                rep.profiles_same.push(p.language);
                continue;
            }
            let name = format!("{}: {}", self.prefix, p.name);
            match self.copy_profile(&p, &name, rep) {
                Ok(()) => rep.profiles.push(format!("{}: {name}", p.language)),
                Err(e) => rep.profiles_skipped.push(format!("{}: {e:#}", p.language)),
            }
        }
        Ok(())
    }

    fn copy_profile(&self, p: &Profile, name: &str, rep: &mut Report) -> Result<()> {
        let of = [("language", p.language.as_str()), ("qualityProfile", p.name.as_str())];
        let backup = self
            .remote
            .get_raw("/api/qualityprofiles/backup", &of)
            .with_context(|| format!("back up {:?}", p.name))?;
        let backup = rename_profile(&String::from_utf8_lossy(&backup), name)?;
        let failures = restore_profile(self.local, &backup).with_context(|| format!("restore {name:?}"))?;
        if failures > 0 {
            rep.rule_failures
                .push(format!("{}: {failures} rules not available locally", p.language));
        }
        let form = [
            ("language", p.language.as_str()),
            ("qualityProfile", name),
            ("project", self.local_key),
        ];
        self.local.post("/api/qualityprofiles/add_project", &form).map(drop)
    }

    fn sync_new_code(&self, rep: &mut Report) -> Result<()> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Period {
            r#type: String,
            value: String,
        }
        let Ok(r) = self
            .remote
            .get::<Period>("/api/new_code_periods/show", &[("project", self.remote_key)])
        else {
            return Ok(()); // older servers: leave the local default
        };
        if ["", "REFERENCE_BRANCH", "SPECIFIC_ANALYSIS"].contains(&r.r#type.as_str()) {
            return Ok(()); // depend on branches/analyses that only exist on the remote
        }
        let mut form = vec![("project", self.local_key), ("type", &r.r#type)];
        if !r.value.is_empty() {
            form.push(("value", &r.value));
        }
        self.local.post("/api/new_code_periods/set", &form)?;
        rep.new_code = Some(format!("{} {}", r.r#type, r.value).trim_end().into());
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Profile {
    name: String,
    language: String,
    is_built_in: bool,
}

/// Sets the <name> of a profile backup.
fn rename_profile(backup: &str, name: &str) -> Result<String> {
    let re = Regex::new(r"(?s)<profile>\s*<name>(.*?)</name>")?;
    let Some(old) = re.captures(backup).and_then(|c| c.get(1)) else {
        bail!("unexpected profile backup format")
    };
    let mut escaped = String::new();
    for c in name.chars() {
        match c {
            '&' => escaped += "&amp;",
            '<' => escaped += "&lt;",
            '>' => escaped += "&gt;",
            '"' => escaped += "&#34;",
            '\'' => escaped += "&#39;",
            _ => escaped.push(c),
        }
    }
    Ok(format!("{}{escaped}{}", &backup[..old.start()], &backup[old.end()..]))
}

/// Uploads a profile backup; returns how many rules the local server didn't know
/// (e.g. from plugins it lacks).
fn restore_profile(local: &Client, backup: &str) -> Result<u64> {
    let boundary = files::random_hex(16)?;
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"backup\"; filename=\"profile.xml\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n{backup}\r\n--{boundary}--\r\n"
    );
    let kind = format!("multipart/form-data; boundary={boundary}");
    let answer = local.post_raw("/api/qualityprofiles/restore", &kind, body.as_bytes())?;
    let v: Value = serde_json::from_slice(&answer).unwrap_or_default();
    Ok(v["ruleFailures"].as_u64().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_profiles_own_name_changes() {
        let xml = "<?xml?><profile>\n<name>Old</name><rules><rule><name>keep</name></rule></rules></profile>";
        let got = super::rename_profile(xml, "ci: A & $1").unwrap();
        assert_eq!(got, xml.replace("Old", "ci: A &amp; $1"));
        assert!(super::rename_profile("<nope/>", "x").is_err());
    }
}

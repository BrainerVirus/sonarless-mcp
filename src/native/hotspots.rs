//! Newer SonarQube servers turn security hotspots into issues: SonarQube Server from
//! 2026.5, Community Build from 26.8. There the hotspot tools say so; on an older
//! server, whose hotspots are still hotspots, nothing changes. The texts are
//! upstream's (HotspotDeprecation), word for word.
use super::api::{Server, ToolError};
use serde_json::Value;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const NOTICE: &str = "Deprecated: Security Hotspots are being migrated to issues. For security findings, prefer \
    search_sonar_issues_in_projects with impactSoftwareQualities=[\"SECURITY\"] (migrated hotspots carry \
    tags=[\"former-hotspot\"]); unmigrated servers may still hold remaining hotspots.";
const NOTICE_WITHOUT_ISSUES: &str = "Deprecated: Security Hotspots are being migrated to issues. Enable the issues toolset to search \
    migrated hotspots as security issues; unmigrated servers may still hold remaining hotspots.";
const EMPTY: &str = "No Security Hotspots were found, which does not mean there are no security risks. Security Hotspots are \
    being migrated to issues on SonarQube Server 2026.5+, SonarQube Community Build 26.8+, and SonarQube \
    Cloud. Use search_sonar_issues_in_projects with impactSoftwareQualities=[\"SECURITY\"] (or \
    tags=[\"former-hotspot\"] for migrated hotspots) to check for security findings.";
const EMPTY_WITHOUT_ISSUES: &str = "No Security Hotspots were found, which does not mean there are no security risks. Security Hotspots are \
    being migrated to issues on SonarQube Server 2026.5+, SonarQube Community Build 26.8+, and SonarQube \
    Cloud. Enable the issues toolset to search migrated hotspots and security findings as issues.";
const INSTRUCTIONS: &str = "\nNote: the `security-hotspots` toolset is deprecated. Security Hotspots are being migrated to issues. \
    For security findings, prefer `search_sonar_issues_in_projects` with \
    `impactSoftwareQualities=[\"SECURITY\"]` (migrated hotspots carry `tags=[\"former-hotspot\"]`); \
    unmigrated servers may still hold remaining hotspots.";
const INSTRUCTIONS_WITHOUT_ISSUES: &str = "\nNote: the `security-hotspots` toolset is deprecated. Security Hotspots are being migrated to issues. \
    Enable the `issues` toolset to search migrated hotspots as security issues; unmigrated servers may \
    still hold remaining hotspots.";

/// What the hotspot tools say on a server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hotspots {
    /// The server has hotspots, or does not say its version.
    Kept,
    /// They are issues, which the issue tools find.
    Issues,
    /// They are issues, and SONARLESS_MCP_TOOLSETS leaves the issue tools out.
    IssuesWithoutTools,
}

impl Hotspots {
    fn pick(self, with: &'static str, without: &'static str) -> Option<&'static str> {
        match self {
            Self::Kept => None,
            Self::Issues => Some(with),
            Self::IssuesWithoutTools => Some(without),
        }
    }

    /// Goes with every answer.
    pub fn notice(self) -> Option<&'static str> {
        self.pick(NOTICE, NOTICE_WITHOUT_ISSUES)
    }

    /// Goes with a search that found none.
    pub fn when_empty(self) -> Option<&'static str> {
        self.pick(EMPTY, EMPTY_WITHOUT_ISSUES)
    }

    /// Goes at the end of the server's instructions.
    pub fn instructions(self) -> Option<&'static str> {
        self.pick(INSTRUCTIONS, INSTRUCTIONS_WITHOUT_ISSUES)
    }

    /// A tool of tools.json, captured from a server without hotspots, as this server
    /// describes it.
    pub fn describe(self, tool: &mut Value) {
        let Some(Value::String(description)) = tool.get_mut("description") else {
            return;
        };
        let Some(own) = description.strip_suffix(NOTICE) else {
            return;
        };
        let own = own.trim_end().to_owned();
        let between = if own.contains('\n') { "\n" } else { " " };
        *description = match self.notice() {
            Some(notice) => format!("{own}{between}{notice}"),
            None => own,
        };
    }
}

/// Whether a server of this version has issues instead of hotspots.
fn are_issues(version: &str) -> bool {
    let numbers = version.trim().split('-').next().unwrap_or_default().split('.');
    let Ok(numbers) = numbers.map(str::parse::<u32>).collect::<Result<Vec<_>, _>>() else {
        return false;
    };
    let release = (numbers[0], numbers.get(1).copied().unwrap_or(0));
    // Server versions name the full year, Community Builds its last two digits;
    // 10.x and older come before both.
    match release.0 {
        2000.. => release >= (2026, 5),
        20.. => release >= (26, 8),
        _ => false,
    }
}

/// How long a server's version is believed: SONARLESS_SONARQUBE_VERSION can change
/// or a remote be upgraded while a gateway runs.
const BELIEVED: Duration = Duration::from_secs(60);
/// How long a server that did not tell is not asked again.
const SILENT: Duration = Duration::from_secs(30);

/// Whether a server has issues instead of hotspots, asked when it matters.
#[derive(Default)]
pub struct Migration(Mutex<Option<(Instant, Option<bool>)>>);

impl Migration {
    pub fn is_done(&self, server: &Server) -> bool {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, done)) = *known
            && at.elapsed() < if done.is_some() { BELIEVED } else { SILENT }
        {
            return done.unwrap_or(false);
        }
        let done = server.version().map(|version| are_issues(&version));
        *known = Some((Instant::now(), done));
        done.unwrap_or(false)
    }
}

/// What a hotspot tool answers when the server no longer has the endpoint.
pub fn or_gone(e: ToolError) -> ToolError {
    match e {
        ToolError::Api { status: 410, .. } | ToolError::Api { no_such_url: true, .. } => {
            ToolError::Failure("Security Hotspots are no longer available on this server, use the issue tools".into())
        }
        e => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hotspots_are_issues_from_the_release_that_moved_them() {
        for (version, issues) in [
            ("26.6.0.123539", false),
            ("26.7.0.1", false),
            ("26.8.0.1", true),
            ("26.12.0.136340", true),
            ("26.12.0.136340-community", true),
            ("27.1", true),
            ("25.12.0.1", false),
            ("2026.4.2.1", false),
            ("2026.5.0.1\n", true),
            ("2027.1", true),
            ("2025.6.1", false),
            ("10.8.1", false),
            ("9.9.8", false),
            ("", false),
            ("unknown", false),
        ] {
            assert_eq!(are_issues(version), issues, "{version}");
        }
    }

    #[test]
    fn a_server_that_changed_its_version_is_noticed() {
        use crate::mcp::shim::testing::{Answer, Http};
        let http = Http::serve(|_| Answer::json("26.12.0.1"));
        let server = Server::new(&http.url);
        let migration = Migration::default();
        let known = |ago: Duration| *migration.0.lock().unwrap() = Some((Instant::now() - ago, Some(false)));
        known(Duration::ZERO);
        assert!(!migration.is_done(&server), "just asked");
        known(Duration::from_secs(60));
        assert!(migration.is_done(&server), "asked again");
    }

    #[test]
    fn a_tool_is_described_for_the_server_it_works_on() {
        let one = |text: &str| json!({"description": format!("{text} {NOTICE}")});
        let described = |mut tool: Value, on: Hotspots| {
            on.describe(&mut tool);
            tool["description"].as_str().unwrap().to_owned()
        };
        assert_eq!(described(one("Search."), Hotspots::Kept), "Search.");
        assert_eq!(described(one("Search."), Hotspots::Issues), format!("Search. {NOTICE}"));
        assert_eq!(
            described(one("Search."), Hotspots::IssuesWithoutTools),
            format!("Search. {NOTICE_WITHOUT_ISSUES}")
        );
        let lines = json!({"description": format!("Change.\n- it\n{NOTICE}")});
        assert_eq!(described(lines.clone(), Hotspots::Kept), "Change.\n- it");
        assert_eq!(described(lines.clone(), Hotspots::Issues), lines["description"]);
        assert_eq!(described(json!({"description": "Other."}), Hotspots::Issues), "Other.");
    }
}

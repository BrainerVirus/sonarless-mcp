//! TOML block editing: one table is replaced as text, everything else is kept.
use anyhow::Result;
use std::path::Path;
use std::{fs, io};

/// A line's table header without spaces and comment, if it is one.
fn header_of(line: &str) -> Option<&str> {
    let line = line.trim();
    line.starts_with('[')
        .then(|| line.split_once('#').map_or(line, |(header, _)| header.trim_end()))
}

/// The lines [start, end) of the table `header` starts: up to the next header.
fn block(lines: &[&str], header: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| header_of(l) == Some(header))?;
    let next = lines[start + 1..].iter().position(|l| header_of(l).is_some());
    Some((start, next.map_or(lines.len(), |n| start + 1 + n)))
}

/// The text of the table starting at `header`, if present.
pub fn body(text: &str, header: &str) -> Option<String> {
    let lines: Vec<_> = text.split('\n').collect();
    block(&lines, header).map(|(start, end)| lines[start..end].join("\n"))
}

/// The line `name = { ... }` defined inside [parent], if any.
pub fn inline<'a>(text: &'a str, parent: &str, name: &str) -> Option<&'a str> {
    let mut inside = false;
    text.split('\n').find(|line| {
        if let Some(header) = header_of(line) {
            inside = header == parent;
            return false;
        }
        inside
            && line
                .split_once('=')
                .is_some_and(|(key, _)| key.trim().trim_matches(['"', '\'']) == name)
    })
}

/// Replaces the table starting at `header` (up to the next table header) with
/// `new`, appends it if absent, or deletes the table when there is none.
pub fn replace(file: &Path, header: &str, new: Option<&str>) -> Result<()> {
    let text = match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        r => r.map_err(|e| super::io_error("open", file, &e))?,
    };
    let lines: Vec<_> = text.split('\n').collect();
    let Some((start, end)) = block(&lines, header) else {
        let Some(new) = new else { return Ok(()) };
        let before = text.trim_end_matches('\n');
        let gap = if before.is_empty() { "" } else { "\n\n" };
        return super::write_file(file, &format!("{before}{gap}{new}"));
    };
    let mut out = lines[..start].to_vec();
    if let Some(new) = new {
        out.extend(new.trim_end_matches('\n').split('\n'));
        if end < lines.len() {
            out.push("");
        }
    }
    out.extend(&lines[end..]);
    super::write_file(file, &format!("{}\n", out.join("\n").trim_end_matches('\n')))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "[mcp_servers.sonarqube]";

    #[test]
    fn a_table_is_appended_replaced_and_removed_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("config.toml");
        let read = || fs::read_to_string(&f).unwrap();
        let other = "model = \"o3\" # mine\n\n[mcp_servers.other]\ncommand = \"x\"\n";
        fs::write(&f, other).unwrap();
        replace(&f, HEADER, Some("[mcp_servers.sonarqube]\ncommand = \"/a\"\n")).unwrap();
        assert_eq!(read(), format!("{other}\n[mcp_servers.sonarqube]\ncommand = \"/a\"\n"));

        fs::write(
            &f,
            "[mcp_servers.sonarqube] # c\ncommand = \"/old\"\n\n[other]\nx = 1\n",
        )
        .unwrap();
        replace(&f, HEADER, Some("[mcp_servers.sonarqube]\ncommand = \"/new\"\n")).unwrap();
        assert_eq!(
            read(),
            "[mcp_servers.sonarqube]\ncommand = \"/new\"\n\n[other]\nx = 1\n"
        );
        replace(&f, HEADER, None).unwrap();
        assert_eq!(read(), "[other]\nx = 1\n");
    }

    #[test]
    fn an_inline_entry_counts_only_inside_its_parent() {
        let text = "[a]\nsonarqube = 1\n[mcp_servers] # c\n\"sonarqube\" = { command = \"x\" }\n";
        assert_eq!(
            inline(text, "[mcp_servers]", "sonarqube"),
            Some("\"sonarqube\" = { command = \"x\" }")
        );
        assert_eq!(inline(text, "[b]", "sonarqube"), None);
    }
}

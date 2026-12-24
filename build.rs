//! Stamps what `sonarless-mcp version` reports. Releases set
//! SONARLESS_BUILD_VERSION, _COMMIT and _DATE; other builds are "dev" and take
//! the commit and its date from git.
use std::process::Command;

fn output(program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success());
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn main() {
    let stamp = |name: &str, fallback: &dyn Fn() -> String| {
        println!("cargo::rerun-if-env-changed={name}");
        let value = std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(fallback);
        println!("cargo::rustc-env={name}={value}");
    };
    stamp("SONARLESS_BUILD_VERSION", &|| "dev".into());
    stamp("SONARLESS_BUILD_COMMIT", &|| {
        output("git", &["rev-parse", "--short=7", "HEAD"])
    });
    stamp("SONARLESS_BUILD_DATE", &|| {
        output("git", &["log", "-1", "--format=%cs"])
    });
    let rustc = output(&std::env::var("RUSTC").unwrap_or_default(), &["--version"]);
    println!(
        "cargo::rustc-env=SONARLESS_BUILD_RUSTC={}",
        rustc.split(' ').nth(1).unwrap_or_default()
    );
    println!("cargo::rerun-if-changed=.git/HEAD");
    println!("cargo::rerun-if-changed=build.rs");
}

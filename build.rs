use std::path::{Path, PathBuf};
use std::process::Command;

fn git_output(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(manifest_dir)
        .env("TZ", "UTC0")
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn git_path(manifest_dir: &Path, rel: &str) -> Option<PathBuf> {
    let p = git_output(manifest_dir, &["rev-parse", "--git-path", rel])?;
    let path = PathBuf::from(p);
    let abs = if path.is_absolute() {
        path
    } else {
        manifest_dir.join(path)
    };
    abs.exists().then_some(abs)
}

fn format_build_version(pkg_version: &str, date: &str, sha: &str) -> Option<String> {
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) || sha.is_empty() {
        return None;
    }
    Some(format!("{pkg_version}+{date}.{sha}"))
}

fn resolve_version(
    pkg_version: &str,
    exact_tag: Option<&str>,
    commit_date: Option<&str>,
    short_sha: Option<&str>,
) -> String {
    if let Some(tag) = exact_tag {
        if tag.strip_prefix('v').unwrap_or(tag) == pkg_version {
            return pkg_version.to_string();
        }
    }

    commit_date
        .zip(short_sha)
        .and_then(|(date, sha)| format_build_version(pkg_version, date, sha))
        .unwrap_or_else(|| pkg_version.to_string())
}

fn emit_git_rerun_hints(manifest_dir: &Path) {
    for rel in ["HEAD", "logs/HEAD", "refs/tags", "packed-refs"] {
        if let Some(path) = git_path(manifest_dir, rel) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    if let Some(branch_ref) = git_output(manifest_dir, &["symbolic-ref", "-q", "HEAD"]) {
        if let Some(path) = git_path(manifest_dir, &branch_ref) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn main() {
    let pkg_version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION is set");
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set"));

    println!("cargo:rerun-if-changed=Cargo.toml");
    emit_git_rerun_hints(&manifest_dir);

    let exact_tag = git_output(
        &manifest_dir,
        &["describe", "--exact-match", "--tags", "--match", "v[0-9]*"],
    );
    let (commit_date, short_sha) = if exact_tag
        .as_deref()
        .is_some_and(|tag| tag.strip_prefix('v').unwrap_or(tag) == pkg_version)
    {
        (None, None)
    } else {
        (
            git_output(
                &manifest_dir,
                &[
                    "show",
                    "-s",
                    "--format=%cd",
                    "--date=format-local:%Y%m%d",
                    "HEAD",
                ],
            ),
            git_output(&manifest_dir, &["rev-parse", "--short", "HEAD"]),
        )
    };

    let version = resolve_version(
        &pkg_version,
        exact_tag.as_deref(),
        commit_date.as_deref(),
        short_sha.as_deref(),
    );
    println!("cargo:rustc-env=DIGIKAM_VERSION={version}");
}

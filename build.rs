use std::path::{Path, PathBuf};
use std::process::Command;

fn git_output(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(manifest_dir)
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

fn format_build_version(pkg_version: &str, count: &str, sha: &str) -> Option<String> {
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) || sha.is_empty() {
        return None;
    }
    Some(format!("{pkg_version}+{count}.{sha}"))
}

fn parse_describe_long(describe: &str) -> Option<(&str, &str, &str)> {
    let mut parts = describe.rsplitn(3, '-');
    let sha_part = parts.next()?;
    let count = parts.next()?;
    let tag = parts.next()?;
    let sha = sha_part.strip_prefix('g')?;
    Some((tag, count, sha))
}

fn resolve_version(
    pkg_version: &str,
    describe_long: Option<&str>,
    rev_count: Option<&str>,
    short_sha: Option<&str>,
) -> String {
    if let Some((tag, count, sha)) = describe_long.and_then(parse_describe_long) {
        if count == "0" && tag.strip_prefix('v').unwrap_or(tag) == pkg_version {
            return pkg_version.to_string();
        }
        if let Some(version) = format_build_version(pkg_version, count, sha) {
            return version;
        }
    }

    rev_count
        .zip(short_sha)
        .and_then(|(count, sha)| format_build_version(pkg_version, count, sha))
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

    let describe_long = git_output(
        &manifest_dir,
        &["describe", "--tags", "--long", "--match", "v[0-9]*"],
    );
    let (rev_count, short_sha) = if describe_long.is_none() {
        (
            git_output(&manifest_dir, &["rev-list", "--count", "HEAD"]),
            git_output(&manifest_dir, &["rev-parse", "--short", "HEAD"]),
        )
    } else {
        (None, None)
    };

    let version = resolve_version(
        &pkg_version,
        describe_long.as_deref(),
        rev_count.as_deref(),
        short_sha.as_deref(),
    );
    println!("cargo:rustc-env=DIGIKAM_VERSION={version}");
}

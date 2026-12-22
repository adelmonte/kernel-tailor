//! The package directory: the build file beside the configuration.

use crate::settings::{Compiler, Settings};
use crate::source::output;
use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

const BUILD_FILE: &str = include_str!("../data/package.build");
const RELEASE_CHECK: &str = include_str!("../data/release-check.toml");

fn new_build_file(set: &Settings, version: &str) -> String {
    let (depends, export) = match set.compiler {
        Compiler::Clang => ("  clang\n  lld\n  llvm\n", "export LLVM=1\n"),
        Compiler::Gcc => ("", ""),
    };
    BUILD_FILE.replace("@NAME@", &set.name).replace("@VERSION@", version).replace("@COMPILER_DEPENDS@", depends).replace("@COMPILER_EXPORT@\n", &format!("{export}\n"))
}

/// Write or update `dir`'s package.build for this release. An existing one
/// keeps everything but its version, patch list and checksums.
pub fn write(dir: &Path, set: &Settings, version: &str, tarball_sum: &str) -> Result<()> {
    let path = dir.join("package.build");
    let pkgver = version.replace("-rc", "rc");
    let old = std::fs::read_to_string(&path).ok();
    let text = old.clone().unwrap_or_else(|| new_build_file(set, &pkgver));
    let uses_clang = text.lines().any(|l| l.trim() == "export LLVM=1");
    if uses_clang != (set.compiler == Compiler::Clang) {
        bail!("{} is for the other compiler than the settings: move it away and run this again", path.display());
    }
    let mut patches: Vec<String> = std::fs::read_dir(dir)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".patch")).collect();
    patches.sort();
    let mut sums = vec![tarball_sum.to_string()];
    if !pkgver.contains("rc") {
        sums.push("SKIP".into()); // the signature
    }
    for f in ["config", "config.required"].into_iter().map(String::from).chain(patches.iter().cloned()) {
        let line = output(Command::new("sha256sum").arg("--").arg(dir.join(&f)))?;
        sums.push(line.split_whitespace().next().unwrap_or("").into());
    }
    let new = update(&text, &pkgver, &patches, &sums, old.is_some()).with_context(|| format!("updating {}", path.display()))?;
    std::fs::write(&path, new)?;
    let check = dir.join("release-check.toml");
    if !check.exists() {
        std::fs::write(check, RELEASE_CHECK.replace("@NAME@", &set.name))?;
    }
    Ok(())
}

fn update(text: &str, pkgver: &str, patches: &[String], sums: &[String], existing: bool) -> Result<String> {
    let array = |v: &[String]| format!("({})", v.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join("\n            "));
    if !text.contains("source+=(config config.required \"${_patches[@]}\")") {
        bail!("its sources aren't the ones kernel-tailor writes, so the checksums are yours to update (package-build sums)");
    }
    let was = value(text, "pkgver")?;
    let mut out = replace(text, "_patches", &array(patches))?;
    out = replace(&out, "sha256sums", &array(sums))?;
    if was != pkgver {
        out = replace(&out, "pkgver", pkgver)?;
        out = replace(&out, "pkgrel", "1")?;
    } else if existing && out != text {
        let rel: u32 = value(text, "pkgrel")?.parse().context("pkgrel isn't a number")?;
        out = replace(&out, "pkgrel", &(rel + 1).to_string())?;
    }
    Ok(out)
}

/// Where a `name=value` line's value is: up to the end of the line, or the
/// closing parenthesis of an array.
fn span(text: &str, name: &str) -> Result<std::ops::Range<usize>> {
    let key = format!("\n{name}=");
    let start = text.find(&key).with_context(|| format!("no {name}= line"))? + key.len();
    let rest = &text[start..];
    let len = if rest.starts_with('(') { rest.find(')').context("an array without an end")? + 1 } else { rest.find('\n').unwrap_or(rest.len()) };
    Ok(start..start + len)
}

fn value<'a>(text: &'a str, name: &str) -> Result<&'a str> {
    Ok(&text[span(text, name)?])
}

fn replace(text: &str, name: &str, value: &str) -> Result<String> {
    let s = span(text, name)?;
    Ok(format!("{}{value}{}", &text[..s.start], &text[s.end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_build_file_and_its_updates() {
        let set = Settings::parse("name = \"linux-box\"").unwrap();
        let sums = |n: usize| (0..n).map(|i| format!("sum{i}")).collect::<Vec<_>>();
        let new = update(&new_build_file(&set, "7.4"), "7.4", &[], &sums(4), false).unwrap();
        assert!(!new.contains('@') || !new.contains("@NAME@") && !new.contains("@COMPILER"));
        assert!(new.contains("\npkgbase=linux-box\n") && new.contains("\npkgrel=1\n") && new.contains("export LLVM=1") && new.contains("  lld\n"));
        // The same again changes nothing; another configuration is a new pkgrel.
        assert_eq!(update(&new, "7.4", &[], &sums(4), true).unwrap(), new);
        let edited = new.replace("make all", "make all # mine");
        let patched = update(&edited, "7.4", &["0001-a.patch".into()], &sums(5), true).unwrap();
        assert!(patched.contains("\npkgrel=2\n") && patched.contains("_patches=('0001-a.patch')") && patched.contains("# mine"));
        let next = update(&patched, "7.4.1", &[], &sums(4), true).unwrap();
        assert!(next.contains("\npkgver=7.4.1\n") && next.contains("\npkgrel=1\n") && next.contains("_patches=()"));
    }

    #[test]
    fn other_sources_are_left_alone() {
        assert!(update("\npkgver=1\npkgrel=1\nsource=(x)\nsha256sums=()\n", "2", &[], &[], true).is_err());
    }
}

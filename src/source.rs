//! Kernel sources from kernel.org, checked against their signatures, and the
//! kernel's own configuration tool.

use crate::settings::Compiler;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Linus Torvalds, Greg Kroah-Hartman.
const SIGNERS: [&str; 2] = ["ABAF11C65A2970B130ABE3C479BE3E4300411886", "647F28654894E3BD457199BE38DBBDC86092693E"];

pub fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd.stdin(Stdio::null()).output().with_context(|| format!("could not start {cmd:?}"))?;
    if !out.status.success() {
        bail!("command failed ({}): {cmd:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn latest() -> Result<String> {
    let text = output(Command::new("curl").args(["-fsSL", "https://www.kernel.org/releases.json"]))?;
    let v: serde_json::Value = serde_json::from_str(&text).context("reading kernel.org's releases.json")?;
    v["latest_stable"]["version"].as_str().map(String::from).context("kernel.org's releases.json names no latest stable")
}

fn valid(version: &str) -> bool {
    version.starts_with(|c: char| c.is_ascii_digit()) && version.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// The release's tarball in the cache, fetched when it isn't there, and its
/// sha256. Its signature is checked the first time.
pub fn tarball(cache: &Path, version: &str) -> Result<(PathBuf, String)> {
    if !valid(version) {
        bail!("{version}: only releases can be fetched; for anything else unpack it and give its directory with --source");
    }
    let file = cache.join(format!("linux-{version}.tar.xz"));
    let sign = cache.join(format!("linux-{version}.tar.sign"));
    let checked = cache.join(format!("linux-{version}.sha256"));
    std::fs::create_dir_all(cache).with_context(|| format!("creating {}", cache.display()))?;
    let major = version.split('.').next().unwrap_or("");
    for f in [&file, &sign] {
        if !f.exists() {
            let name = f.file_name().unwrap().to_string_lossy();
            eprintln!(":: fetching {name}");
            let part = cache.join(format!("{name}.part"));
            output(Command::new("curl").args(["-fsSL", "-o"]).arg(&part).arg(format!("https://cdn.kernel.org/pub/linux/kernel/v{major}.x/{name}")))?;
            std::fs::rename(&part, f)?;
        }
    }
    let sum = output(Command::new("sha256sum").arg("--").arg(&file))?.split_whitespace().next().unwrap_or("").to_string();
    if std::fs::read_to_string(&checked).is_ok_and(|s| s.trim() == sum) {
        return Ok((file, sum));
    }
    verify(&file, &sign)?;
    std::fs::write(&checked, format!("{sum}\n"))?;
    Ok((file, sum))
}

/// kernel.org signs the tar, not the .xz.
fn verify(file: &Path, sign: &Path) -> Result<()> {
    eprintln!(":: checking the signature");
    let mut xz = Command::new("xz").arg("-dc").arg(file).stdout(Stdio::piped()).spawn().context("could not start xz")?;
    let out = Command::new("gpg").args(["--batch", "--status-fd", "1", "--verify"]).arg(sign).arg("-").stdin(xz.stdout.take().unwrap()).output().context("could not start gpg")?;
    let unpacked = xz.wait()?.success();
    let status = String::from_utf8_lossy(&out.stdout);
    if status.contains("[GNUPG:] NO_PUBKEY") {
        bail!("the kernel's signing keys aren't in your keyring; get them with\n  gpg --locate-keys torvalds@kernel.org gregkh@kernel.org");
    }
    // The last word of VALIDSIG is the primary key's fingerprint.
    let signer = status.lines().find_map(|l| l.strip_prefix("[GNUPG:] VALIDSIG ")).and_then(|l| l.split_whitespace().last());
    if !unpacked || !out.status.success() || !signer.is_some_and(|s| SIGNERS.contains(&s)) {
        bail!("{} isn't signed by a kernel release key:\n{}", file.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The unpacked source of a release.
pub fn tree(cache: &Path, version: &str) -> Result<PathBuf> {
    let dir = cache.join(format!("linux-{version}"));
    if !dir.join("Kconfig").exists() {
        let (file, _) = tarball(cache, version)?;
        eprintln!(":: unpacking {}", file.display());
        let new = cache.join(format!("linux-{version}.new"));
        let _ = std::fs::remove_dir_all(&new);
        std::fs::create_dir_all(&new)?;
        output(Command::new("tar").arg("-xf").arg(&file).arg("-C").arg(&new).arg("--strip-components=1"))?;
        std::fs::rename(&new, &dir)?;
    }
    Ok(dir)
}

/// The version a source tree says it is: 7.4, 7.4.1, 7.5-rc2.
pub fn version_of(tree: &Path) -> Result<String> {
    let text = std::fs::read_to_string(tree.join("Makefile")).with_context(|| format!("{} isn't a kernel source tree", tree.display()))?;
    let field = |k: &str| text.lines().take(10).find_map(|l| l.split_once('=').filter(|(n, _)| n.trim() == k).map(|x| x.1.trim().to_string())).unwrap_or_default();
    let (v, p, s) = (field("VERSION"), field("PATCHLEVEL"), field("SUBLEVEL"));
    Ok(format!("{v}.{p}{}{}", if s == "0" || s.is_empty() { String::new() } else { format!(".{s}") }, field("EXTRAVERSION")))
}

/// Kconfig asks the compiler and pahole what they can do and drops every
/// option they can't, so they have to be here. The compiler to ask with is
/// gcc when clang is wanted but only on the build server.
pub fn tools(compiler: Compiler) -> Result<Compiler> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let missing = |names: &[&'static str]| -> Vec<&'static str> { names.iter().copied().filter(|t| !std::env::split_paths(&path).any(|d| d.join(t).exists())).collect() };
    let mut lost = missing(&["make", "flex", "bison", "perl", "pahole"]);
    let mut ask = compiler;
    if compiler == Compiler::Gcc || !missing(&["clang", "ld.lld", "llvm-ar", "llvm-nm"]).is_empty() {
        lost.extend(missing(&["gcc", "ld"]));
        ask = Compiler::Gcc;
    }
    if !lost.is_empty() {
        bail!("not installed: {}. The kernel's configuration depends on them; without them options would be lost", lost.join(", "));
    }
    Ok(ask)
}

/// `make olddefconfig` on the .config in `out`, outside the source tree.
pub fn olddefconfig(tree: &Path, out: &Path, compiler: Compiler) -> Result<()> {
    let mut c = Command::new("make");
    c.arg("-s").arg("-C").arg(tree).arg(format!("O={}", out.display())).arg("ARCH=x86_64");
    if compiler == Compiler::Clang {
        c.arg("LLVM=1");
    }
    // Flags meant for programs would reach the kernel's compiler tests.
    for v in ["CFLAGS", "CXXFLAGS", "LDFLAGS", "KCFLAGS", "MAKEFLAGS"] {
        c.env_remove(v);
    }
    output(c.arg("olddefconfig")).map(|_| ())
}

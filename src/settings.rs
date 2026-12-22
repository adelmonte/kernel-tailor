//! /etc/kernel-tailor.toml. Every setting is optional; the profile gives the
//! ones left out.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Desktop,
    Laptop,
    Server,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Compiler {
    Clang,
    Gcc,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Lto {
    Full,
    Thin,
    Off,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Preempt {
    Full,
    Lazy,
    Voluntary,
    None,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Hardening {
    Default,
    Off,
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Hugepages {
    Always,
    Madvise,
}

/// `"detect"` or a number.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(untagged)]
pub enum Cpus {
    Count(u32),
    Word(String),
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    name: Option<String>,
    profile: Option<Profile>,
    compiler: Option<Compiler>,
    lto: Option<Lto>,
    hz: Option<u32>,
    preempt: Option<Preempt>,
    hugepages: Option<Hugepages>,
    mitigations: Option<bool>,
    hardening: Option<Hardening>,
    guest: Option<bool>,
    boot_builtin: Option<bool>,
    cpus: Option<Cpus>,
    #[serde(default)]
    drop: Vec<String>,
    #[serde(default)]
    keep: Vec<String>,
    #[serde(default)]
    ignore: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub name: String,
    pub profile: Profile,
    pub compiler: Compiler,
    pub lto: Lto,
    pub hz: u32,
    pub preempt: Preempt,
    pub hugepages: Hugepages,
    pub mitigations: bool,
    pub hardening: Hardening,
    pub guest: bool,
    pub boot_builtin: bool,
    /// None: the scanned machine's.
    pub cpus: Option<u32>,
    pub drop: Vec<String>,
    pub keep: Vec<String>,
    pub ignore: Vec<String>,
}

impl Settings {
    /// A missing file is all defaults, unless it was asked for by name.
    pub fn load(path: &Path, named: bool) -> Result<Settings> {
        match std::fs::read_to_string(path) {
            Ok(t) => Settings::parse(&t).with_context(|| format!("reading {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !named => Settings::parse(""),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Settings> {
        let f: File = toml::from_str(text)?;
        let profile = f.profile.unwrap_or(Profile::Desktop);
        let server = profile == Profile::Server;
        let compiler = f.compiler.unwrap_or(Compiler::Clang);
        let name = f.name.unwrap_or("linux-native".into());
        if !name.starts_with("linux-") || name.len() < 7 || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_+.".contains(c)) {
            bail!("name = \"{name}\": it has to be linux-<something>, in lower case");
        }
        let lto = match (compiler, f.lto) {
            (Compiler::Gcc, Some(Lto::Full | Lto::Thin)) => bail!("lto needs compiler = \"clang\""),
            (Compiler::Gcc, _) => Lto::Off,
            (_, Some(l)) => l,
            _ if server => Lto::Thin,
            _ => Lto::Full,
        };
        let hz = f.hz.unwrap_or(if server { 250 } else { 1000 });
        if ![100, 250, 300, 1000].contains(&hz) {
            bail!("hz = {hz}: it can be 100, 250, 300 or 1000");
        }
        let cpus = match f.cpus {
            Some(Cpus::Count(0)) => bail!("cpus = 0"),
            Some(Cpus::Count(n)) => Some(n),
            Some(Cpus::Word(w)) if w != "detect" => bail!("cpus = \"{w}\": it can be \"detect\" or a number"),
            _ => None,
        };
        let symbol = |s: &String| s.strip_prefix("CONFIG_").unwrap_or(s).to_string();
        Ok(Settings {
            name,
            profile,
            compiler,
            lto,
            hz,
            preempt: f.preempt.unwrap_or(if server { Preempt::Voluntary } else { Preempt::Full }),
            hugepages: f.hugepages.unwrap_or(if profile == Profile::Desktop { Hugepages::Always } else { Hugepages::Madvise }),
            mitigations: f.mitigations.unwrap_or(true),
            hardening: f.hardening.unwrap_or(Hardening::Default),
            guest: f.guest.unwrap_or(server),
            boot_builtin: f.boot_builtin.unwrap_or(true),
            cpus,
            drop: f.drop.iter().map(symbol).collect(),
            keep: f.keep.iter().map(symbol).collect(),
            ignore: f.ignore,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_and_their_exceptions() {
        let d = Settings::parse("").unwrap();
        assert_eq!((d.name.as_str(), d.hz, d.preempt, d.lto, d.mitigations), ("linux-native", 1000, Preempt::Full, Lto::Full, true));
        let s = Settings::parse("profile = \"server\"\nhz = 300\n").unwrap();
        assert_eq!((s.hz, s.preempt, s.lto, s.guest), (300, Preempt::Voluntary, Lto::Thin, true));
        assert_eq!(Settings::parse("compiler = \"gcc\"").unwrap().lto, Lto::Off);
        assert_eq!(Settings::parse("drop = [\"CONFIG_DRM_I915\"]").unwrap().drop, ["DRM_I915"]);
    }

    #[test]
    fn mistakes_are_errors() {
        for bad in ["hz = 500", "compiler = \"gcc\"\nlto = \"thin\"", "name = \"linux\"", "name = \"linux-a b\"", "cpus = \"many\"", "nmae = \"x\""] {
            assert!(Settings::parse(bad).is_err(), "{bad}");
        }
    }
}

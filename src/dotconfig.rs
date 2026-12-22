//! A .config file: symbol values, read and written the way Kconfig does.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

/// A tristate value; `y > m > n`, so Kconfig's `&&` and `||` are min and max.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tri {
    N,
    M,
    Y,
}

#[derive(Clone, Debug, Default)]
pub struct DotConfig {
    /// Symbol (without CONFIG_) to its value as written: y, m, 1000, "text".
    /// A symbol that is "not set" is n.
    values: BTreeMap<String, String>,
    /// The kernel version the header names, when there is one.
    pub version: Option<String>,
}

impl DotConfig {
    pub fn load(path: &Path) -> Result<DotConfig> {
        Ok(DotConfig::parse(&std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?))
    }

    pub fn parse(text: &str) -> DotConfig {
        let mut c = DotConfig::default();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("CONFIG_") {
                if let Some((name, value)) = rest.split_once('=') {
                    c.values.insert(name.into(), value.into());
                }
            } else if let Some(name) = line.strip_prefix("# CONFIG_").and_then(|r| r.strip_suffix(" is not set")) {
                c.values.insert(name.into(), "n".into());
            } else if let Some(v) = line.strip_prefix("# Linux/").and_then(|r| r.strip_suffix(" Kernel Configuration")) {
                c.version = v.split_whitespace().nth(1).map(String::from);
            }
        }
        c
    }

    pub fn text(&self) -> String {
        self.values
            .iter()
            .map(|(k, v)| if v == "n" { format!("# CONFIG_{k} is not set\n") } else { format!("CONFIG_{k}={v}\n") })
            .collect()
    }

    pub fn raw(&self, sym: &str) -> Option<&str> {
        self.values.get(sym).map(String::as_str)
    }

    pub fn tri(&self, sym: &str) -> Tri {
        match self.raw(sym) {
            Some("y") => Tri::Y,
            Some("m") => Tri::M,
            _ => Tri::N,
        }
    }

    pub fn on(&self, sym: &str) -> bool {
        self.tri(sym) != Tri::N
    }

    pub fn set(&mut self, sym: &str, value: &str) {
        self.values.insert(sym.into(), value.into());
    }

    pub fn modules(&self) -> impl Iterator<Item = &str> {
        self.values.iter().filter(|(_, v)| *v == "m").map(|(k, _)| k.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes() {
        let c = DotConfig::parse("# Linux/x86 7.4.0 Kernel Configuration\nCONFIG_A=y\nCONFIG_B=m\n# CONFIG_C is not set\nCONFIG_HZ=1000\nCONFIG_S=\"a=b\"\n");
        assert_eq!(c.version.as_deref(), Some("7.4.0"));
        assert_eq!((c.tri("A"), c.tri("B"), c.tri("C"), c.tri("GONE")), (Tri::Y, Tri::M, Tri::N, Tri::N));
        assert_eq!(c.raw("S"), Some("\"a=b\""));
        assert!(c.text().contains("# CONFIG_C is not set\n") && c.text().contains("CONFIG_HZ=1000\n"));
    }
}

//! Which Kconfig symbols build a module, read from the kernel's Makefiles.

use crate::alias::normal;
use anyhow::{Result, bail};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
struct Rule {
    dir: String,
    /// None for `obj-m` and `obj-y`: whatever lets make into the directory decides.
    symbol: Option<String>,
}

#[derive(Default)]
pub struct Makefiles {
    modules: BTreeMap<String, Vec<Rule>>,
    /// Directory to the symbols that let make into it.
    gates: BTreeMap<String, BTreeSet<String>>,
}

impl Makefiles {
    pub fn read(src: &Path) -> Result<Makefiles> {
        let mut m = Makefiles::default();
        m.walk(src, "")?;
        if m.modules.is_empty() {
            bail!("{} has no kernel Makefiles", src.display());
        }
        Ok(m)
    }

    fn walk(&mut self, src: &Path, dir: &str) -> Result<()> {
        if matches!(dir, "tools" | "scripts" | "Documentation" | "samples" | "usr" | "rust") {
            return Ok(());
        }
        // Kbuild wins over Makefile in one directory, as in make.
        for name in ["Kbuild", "Makefile"] {
            if let Ok(text) = std::fs::read_to_string(src.join(dir).join(name)) {
                self.add(dir, &text);
                if !dir.starts_with("arch/") && !dir.is_empty() {
                    break;
                }
            }
        }
        for e in std::fs::read_dir(src.join(dir))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            if !e.file_type()?.is_dir() || name.starts_with('.') || (dir == "arch" && name != "x86") {
                continue;
            }
            self.walk(src, &if dir.is_empty() { name } else { format!("{dir}/{name}") })?;
        }
        Ok(())
    }

    fn add(&mut self, dir: &str, text: &str) {
        for line in text.replace("\\\n", " ").lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            // Module names some directories put a prefix on in a foreach.
            let (rest, prefix) = if let Some(r) = line.strip_prefix("obj-") {
                (r, "")
            } else if let Some(r) = line.strip_prefix("intel-target-") {
                (r, "intel_")
            } else {
                continue;
            };
            let Some((left, right)) = rest.split_once('=') else { continue };
            let left = left.trim_end_matches(['+', ':', '?']).trim();
            // `$(subst m,y,$(CONFIG_X))` is code built in for a module, not a module.
            let always_in = left.contains("subst m,y") || left.contains("if ");
            let symbol = match left.rfind("CONFIG_") {
                Some(i) => Some(left[i + 7..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>()),
                None if left == "m" || left == "y" => None,
                None => continue,
            };
            for word in right.split_whitespace() {
                if let Some(obj) = word.strip_suffix(".o") {
                    if !always_in && !obj.contains(['$', '/']) {
                        let rule = Rule { dir: dir.into(), symbol: symbol.clone() };
                        self.modules.entry(format!("{prefix}{}", normal(obj))).or_default().push(rule);
                    }
                } else if let (Some(sub), Some(s)) = (word.strip_suffix('/'), &symbol) {
                    let path = if dir.is_empty() { sub.to_string() } else { format!("{dir}/{sub}") };
                    self.gates.entry(path).or_default().insert(s.clone());
                }
            }
        }
    }

    /// The symbols any one of which builds the module; None when no Makefile
    /// has it. `dir` is where the scanned kernel had it, to tell apart modules
    /// of the same name.
    pub fn symbols(&self, module: &str, dir: &str) -> Option<BTreeSet<String>> {
        let all = self.modules.get(module)?;
        let here: Vec<&Rule> = all.iter().filter(|r| r.dir == dir).collect();
        let rules = if here.is_empty() { all.iter().collect() } else { here };
        let mut out = BTreeSet::new();
        for r in rules {
            match &r.symbol {
                Some(s) => {
                    out.insert(s.clone());
                }
                None => out.extend(self.gate(&r.dir)),
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn gate(&self, dir: &str) -> BTreeSet<String> {
        let mut d = dir;
        loop {
            if let Some(g) = self.gates.get(d) {
                return g.clone();
            }
            match d.rsplit_once('/') {
                Some((up, _)) => d = up,
                None => return BTreeSet::new(),
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn from(files: &[(&str, &str)]) -> Makefiles {
        let mut m = Makefiles::default();
        for (dir, text) in files {
            m.add(dir, text);
        }
        m
    }

    fn syms(m: &Makefiles, module: &str, dir: &str) -> Vec<String> {
        m.symbols(module, dir).unwrap_or_default().into_iter().collect()
    }

    #[test]
    fn finds_symbols() {
        let m = from(&[
            ("drivers/nvme/host", "obj-$(CONFIG_NVME_CORE) += nvme-core.o\nobj-$(CONFIG_BLK_DEV_NVME)\t+= nvme.o\nnvme-y += pci.o\n"),
            ("drivers/platform/x86/intel", "intel-target-$(CONFIG_INTEL_HID_EVENT)\t\t+= hid.o\n"),
            ("net", "obj-$(CONFIG_WIRED) += \\\n  one.o \\\n  two.o # three.o\n"),
            ("net/l2tp", "obj-$(subst y,$(CONFIG_L2TP),$(CONFIG_L2TP_IP)) += l2tp_ip.o\n"),
            ("net/8021q", "obj-$(subst m,y,$(CONFIG_VLAN_8021Q)) += vlan_core.o\n"),
            ("drivers", "obj-$(CONFIG_GPU) += gpu/\n"),
            ("drivers/gpu", "obj-m += only.o\n"),
        ]);
        assert_eq!(syms(&m, "nvme", ""), ["BLK_DEV_NVME"]);
        assert_eq!(syms(&m, "nvme_core", ""), ["NVME_CORE"]);
        assert_eq!(syms(&m, "intel_hid", ""), ["INTEL_HID_EVENT"]);
        assert_eq!(syms(&m, "two", ""), ["WIRED"]);
        assert_eq!(syms(&m, "l2tp_ip", ""), ["L2TP_IP"]);
        assert_eq!(syms(&m, "only", ""), ["GPU"]);
        for gone in ["pci", "three", "vlan_core"] {
            assert_eq!(m.symbols(gone, ""), None, "{gone}");
        }
    }

    #[test]
    fn same_name_in_two_places() {
        let m = from(&[("drivers/a", "obj-$(CONFIG_A) += core.o\n"), ("drivers/b", "obj-$(CONFIG_B) += core.o\n")]);
        assert_eq!(syms(&m, "core", "drivers/b"), ["B"]);
        assert_eq!(syms(&m, "core", ""), ["A", "B"]);
    }
}

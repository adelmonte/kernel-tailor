//! Does a finished configuration build a kernel for the scanned machine?

use crate::alias::normal;
use crate::dotconfig::DotConfig;
use crate::kconfig::Kconfig;
use crate::makefile::Makefiles;
use crate::scan::Scan;
use crate::settings::Settings;
use crate::trim::{self, Candidate, Want};
use std::collections::BTreeSet;

/// Without these, built in, no machine here gets as far as its init.
const ESSENTIAL: &[&str] = &[
    "64BIT", "SMP", "PCI", "ACPI", "MODULES", "BLOCK", "BLK_DEV_INITRD", "RD_ZSTD", "RELOCATABLE", "MULTIUSER", "BINFMT_ELF", "BINFMT_SCRIPT", "PROC_FS", "SYSFS",
    "TMPFS", "DEVTMPFS", "TTY", "VT", "UNIX98_PTYS", "UNIX", "NET", "INET", "FUTEX", "EPOLL", "SIGNALFD", "TIMERFD", "EVENTFD", "INOTIFY_USER", "CGROUPS", "NAMESPACES",
    "SECCOMP", "FW_LOADER", "MICROCODE", "INPUT",
];

pub struct Report {
    pub wants: Vec<Want>,
    /// Built by nothing in this configuration: (name, why it's wanted, what's off, boot).
    pub missing: Vec<(String, String, String, bool)>,
    /// Loaded on the machine but not in this kernel's source.
    pub gone: Vec<Candidate>,
    /// Wanted by the scan only as a possible driver, and not in the source.
    pub skipped: Vec<String>,
    /// Off because `drop` says so.
    pub dropped: Vec<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.missing.is_empty() && self.gone.is_empty()
    }

    /// The modules and symbols each later release has to go on building.
    pub fn required(&self, set: &Settings) -> String {
        let mut out = String::from("# What this machine needs: a name, then the symbols any of which provides it.\n# Written by kernel-tailor; package.build checks each release against it.\n");
        for w in self.wants.iter().filter(|w| !self.dropped.contains(&w.name)) {
            out += &format!("{} {}\n", w.name, w.symbols.iter().cloned().collect::<Vec<_>>().join(" "));
        }
        // Kconfig drops this one without a word when the compiler isn't clang.
        for c in crate::tune::lto(set).iter().filter(|c| c.value == "y" && c.symbol != "LTO_NONE") {
            out += &format!("lto {}\n", c.symbol);
        }
        out
    }
}

pub fn candidates(scan: &Scan, set: &Settings, extra: &[String]) -> Vec<Candidate> {
    let mut all = vec![];
    for (name, m) in &scan.modules {
        let boot = scan.boot.modules.contains(name);
        all.push(Candidate { name: name.clone(), dir: m.dir.clone(), boot, why: m.why.clone(), must_exist: boot || m.why == "loaded" });
    }
    for name in extra {
        all.push(Candidate { name: name.clone(), dir: String::new(), boot: false, why: "modules.extra".into(), must_exist: true });
    }
    for name in &set.keep {
        all.push(Candidate { name: name.clone(), dir: String::new(), boot: false, why: "keep in the settings".into(), must_exist: true });
    }
    let ignore: BTreeSet<String> = set.ignore.iter().map(|n| normal(n)).collect();
    all.retain(|c| c.boot || !ignore.contains(&normal(&c.name)));
    // Last, so that what was scanned keeps its own reason.
    all.extend(trim::always_kept().into_iter().filter(|c| !ignore.contains(&normal(&c.name))));
    all
}

pub fn essentials(scan: &Scan, kconfig: &Kconfig) -> Vec<Want> {
    let mut names: Vec<&str> = ESSENTIAL.to_vec();
    if scan.boot.efi {
        names.extend(["EFI", "EFI_STUB", "EFI_PARTITION"]);
    }
    for c in &scan.firmware.compression {
        names.push(match c.as_str() {
            "xz" => "FW_LOADER_COMPRESS_XZ",
            _ => "FW_LOADER_COMPRESS_ZSTD",
        });
    }
    names.push(match scan.cpu.vendor.as_str() {
        "GenuineIntel" => "CPU_SUP_INTEL",
        "AuthenticAMD" => "CPU_SUP_AMD",
        "HygonGenuine" => "CPU_SUP_HYGON",
        _ => "64BIT",
    });
    if scan.cpu.guest {
        names.push("HYPERVISOR_GUEST");
    }
    let known = names.into_iter().filter(|n| kconfig.entries.contains_key(*n));
    known.map(|n| Want { name: n.into(), symbols: BTreeSet::from([n.to_string()]), boot: true, why: "every machine needs it".into() }).collect()
}

pub fn run(cfg: &DotConfig, scan: &Scan, set: &Settings, extra: &[String], makefiles: &Makefiles, kconfig: &Kconfig) -> Report {
    let (mut wants, mut unknown) = trim::resolve(candidates(scan, set, extra), makefiles, kconfig);
    // What the machine boots from can only be ignored when there's nothing to build.
    unknown.retain(|c| !set.ignore.iter().any(|n| normal(n) == normal(&c.name)));
    wants.extend(essentials(scan, kconfig));
    let drop: BTreeSet<String> = set.drop.iter().cloned().collect();
    let mut missing: Vec<(String, String, String, bool)> = trim::missing(&wants, cfg, &drop)
        .into_iter()
        .map(|w| (w.name.clone(), w.why.clone(), w.symbols.iter().map(|s| kconfig.why_off(s, cfg)).collect::<Vec<_>>().join("; "), w.boot))
        .collect();
    let cpus = cfg.raw("NR_CPUS").and_then(|n| n.parse::<u32>().ok()).unwrap_or(1);
    if cpus < scan.cpu.threads {
        missing.push(("NR_CPUS".into(), "CPU threads".into(), format!("{cpus}, and the machine has {}", scan.cpu.threads), false));
    }
    missing.sort_by_key(|m| (!m.3, m.0.clone()));
    let off: BTreeSet<&str> = missing.iter().map(|m| m.0.as_str()).collect();
    let dropped = wants.iter().filter(|w| !w.symbols.iter().any(|s| cfg.on(s)) && !off.contains(w.name.as_str())).map(|w| w.name.clone()).collect();
    let (gone, skipped): (Vec<Candidate>, Vec<Candidate>) = unknown.into_iter().partition(|c| c.must_exist);
    Report { missing, gone, dropped, skipped: skipped.into_iter().map(|c| c.name).collect(), wants }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Module;
    use crate::{kconfig, makefile};

    fn report(cfg: &str, set: &str) -> Report {
        let mut scan = Scan::default();
        for (name, why) in [("nvme", "root filesystem"), ("wifi", "loaded"), ("away", "loaded"), ("maybe", "device pci:x")] {
            scan.modules.insert(name.into(), Module { dir: String::new(), why: why.into() });
        }
        scan.boot.modules.insert("nvme".into());
        scan.cpu.threads = 8;
        let k = kconfig::tests::from("config NVME\n\ttristate \"n\"\nconfig NET\n\tbool \"n\"\nconfig WIFI\n\ttristate \"w\"\n\tdepends on NET\n");
        let m = makefile::tests::from(&[("d", "obj-$(CONFIG_NVME) += nvme.o\nobj-$(CONFIG_WIFI) += wifi.o\n")]);
        run(&DotConfig::parse(cfg), &scan, &Settings::parse(set).unwrap(), &[], &m, &k)
    }

    fn missing(r: &Report) -> Vec<&str> {
        r.missing.iter().map(|m| m.0.as_str()).collect()
    }

    #[test]
    fn passes_only_with_everything_there() {
        let r = report("CONFIG_NVME=y\nCONFIG_NET=y\nCONFIG_WIFI=m\nCONFIG_NR_CPUS=8\n", "ignore = [\"away\"]");
        assert!(r.ok() && r.skipped.contains(&"maybe".to_string()));
        assert!(r.required(&Settings::parse("").unwrap()).contains("\nwifi WIFI\n") && r.required(&Settings::parse("").unwrap()).contains("\nnvme NVME\n") && r.required(&Settings::parse("").unwrap()).contains("\nlto LTO_CLANG_FULL\n"));
    }

    #[test]
    fn a_symbol_kconfig_dropped_is_named_with_the_reason() {
        let r = report("CONFIG_NVME=m\n# CONFIG_WIFI is not set\nCONFIG_NR_CPUS=8\n", "ignore = [\"away\"]");
        assert_eq!(missing(&r), ["NET", "wifi"]);
        assert_eq!(r.missing[1].2, "WIFI: depends on NET");
    }

    #[test]
    fn a_module_the_source_lost_fails() {
        let r = report("CONFIG_NVME=m\nCONFIG_NET=y\nCONFIG_WIFI=m\nCONFIG_NR_CPUS=8\n", "");
        assert!(!r.ok() && r.missing.is_empty() && r.gone[0].name == "away");
    }

    #[test]
    fn boot_drivers_cannot_be_dropped_or_ignored() {
        let r = report("CONFIG_NET=y\nCONFIG_NR_CPUS=8\n", "drop = [\"NVME\", \"WIFI\"]\nignore = [\"nvme\", \"away\"]");
        assert_eq!(missing(&r), ["nvme"]);
        assert!(r.missing[0].3 && r.dropped == ["wifi"]);
        assert!(!r.required(&Settings::parse("").unwrap()).contains("wifi"));
    }

    #[test]
    fn too_few_cpus_fail() {
        let r = report("CONFIG_NVME=m\nCONFIG_NET=y\nCONFIG_WIFI=m\nCONFIG_NR_CPUS=4\n", "ignore = [\"away\"]");
        assert_eq!(missing(&r), ["NR_CPUS"]);
    }
}

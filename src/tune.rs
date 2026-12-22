//! The choices put on top of the trimmed configuration.

use crate::dotconfig::DotConfig;
use crate::scan::Scan;
use crate::settings::{Compiler, Hardening, Hugepages, Lto, Preempt, Profile, Settings};
use std::collections::BTreeSet;

pub struct Change {
    pub symbol: &'static str,
    pub value: String,
}

const INTEL: &[&str] = &[
    "CPU_SUP_INTEL", "KVM_INTEL", "X86_INTEL_PSTATE", "X86_MCE_INTEL", "INTEL_IDLE", "INTEL_IOMMU", "INTEL_TDX_GUEST", "INTEL_TDX_HOST", "X86_SGX",
];
const AMD: &[&str] = &[
    "CPU_SUP_AMD", "KVM_AMD", "AMD_MEM_ENCRYPT", "X86_AMD_PSTATE", "X86_MCE_AMD", "X86_AMD_PLATFORM_DEVICE", "AMD_IOMMU", "AMD_3D_VCACHE", "AMD_WBRF",
    "PINCTRL_AMD", "SND_SOC_SOF_AMD_TOPLEVEL", "SOUNDWIRE_AMD", "USB_PCI_AMD",
];

/// The changes for these settings and this machine. `full` is the full
/// configuration, which shows what this kernel version offers. The second
/// list is what couldn't be done as asked.
pub fn plan(set: &Settings, scan: &Scan, full: &DotConfig) -> (Vec<Change>, Vec<String>) {
    let mut c: Vec<Change> = vec![];
    let mut notes = vec![];
    let mut put = |on: bool, symbols: &[&'static str]| c.extend(symbols.iter().map(|s| Change { symbol: s, value: if on { "y" } else { "n" }.into() }));

    // CPU
    put(true, &["EXPERT", "PROCESSOR_SELECT"]);
    // -march comes in KCFLAGS, for the machine it's built for.
    put(false, &["X86_NATIVE_CPU"]);
    let vendor = scan.cpu.vendor.as_str();
    let hygon = vendor == "HygonGenuine";
    match vendor {
        "GenuineIntel" => put(false, AMD),
        // A Hygon is an AMD design and shares its code.
        "AuthenticAMD" | "HygonGenuine" => put(false, INTEL),
        _ => notes.push(format!("CPU vendor \"{vendor}\": support for every vendor is kept")),
    }
    if matches!(vendor, "GenuineIntel" | "AuthenticAMD" | "HygonGenuine") {
        put(false, &["CPU_SUP_CENTAUR", "CPU_SUP_ZHAOXIN"]);
        put(hygon, &["CPU_SUP_HYGON"]);
    }
    put(false, &["MAXSMP"]);
    if scan.cpu.nodes <= 1 {
        put(false, &["NUMA"]);
    }
    if scan.cpu.guest && !set.guest {
        notes.push("the scan ran in a virtual machine: guest support is kept".into());
    } else if !set.guest {
        put(false, &["HYPERVISOR_GUEST", "XEN"]);
    }

    // Timer and preemption
    put(false, &["NO_HZ_FULL", "HZ_100", "HZ_250", "HZ_300", "HZ_1000"]);
    put(true, &["NO_HZ_IDLE"]);
    put(true, &[match set.hz {
        100 => "HZ_100",
        250 => "HZ_250",
        300 => "HZ_300",
        _ => "HZ_1000",
    }]);
    let mut preempt = set.preempt;
    if matches!(preempt, Preempt::Voluntary | Preempt::None) && full.on("ARCH_HAS_PREEMPT_LAZY") {
        notes.push(format!("preempt = \"{}\": this kernel only has full and lazy on x86; lazy is used", format!("{preempt:?}").to_lowercase()));
        preempt = Preempt::Lazy;
    }
    put(false, &["PREEMPT", "PREEMPT_LAZY", "PREEMPT_VOLUNTARY", "PREEMPT_NONE", "PREEMPT_RT"]);
    put(true, &["PREEMPT_DYNAMIC"]);
    put(true, &[match preempt {
        Preempt::Full => "PREEMPT",
        Preempt::Lazy => "PREEMPT_LAZY",
        Preempt::Voluntary => "PREEMPT_VOLUNTARY",
        Preempt::None => "PREEMPT_NONE",
    }]);

    // Memory and scheduling
    put(false, &["TRANSPARENT_HUGEPAGE_ALWAYS", "TRANSPARENT_HUGEPAGE_MADVISE", "TRANSPARENT_HUGEPAGE_NEVER"]);
    put(true, &["TRANSPARENT_HUGEPAGE", match set.hugepages {
        Hugepages::Always => "TRANSPARENT_HUGEPAGE_ALWAYS",
        Hugepages::Madvise => "TRANSPARENT_HUGEPAGE_MADVISE",
    }]);
    put(true, &["SCHED_CLASS_EXT", "LRU_GEN", "LRU_GEN_ENABLED"]);
    if set.profile == Profile::Laptop {
        put(true, &["RCU_EXPERT", "RCU_NOCB_CPU", "RCU_LAZY", "RCU_LAZY_DEFAULT_OFF"]);
    }

    // RUST needs the Rust library's source, which the build doesn't have.
    put(false, &["SCHEDSTATS", "PM_DEBUG", "ACPI_DEBUG", "RUST", "WERROR", "LOCALVERSION_AUTO"]);

    if !set.mitigations {
        put(false, &["CPU_MITIGATIONS"]);
    }
    if set.hardening == Hardening::Off {
        put(false, &[
            "INIT_ON_ALLOC_DEFAULT_ON", "INIT_ON_FREE_DEFAULT_ON", "INIT_STACK_ALL_ZERO", "SLAB_FREELIST_HARDENED", "SLAB_FREELIST_RANDOM",
            "RANDOMIZE_KSTACK_OFFSET_DEFAULT", "HARDENED_USERCOPY", "X86_KERNEL_IBT", "SECURITY_SELINUX", "SECURITY_APPARMOR", "SECURITY_TOMOYO",
            "SECURITY_SMACK", "INTEGRITY", "IMA", "EVM", "AUDIT", "SECURITY_LOCKDOWN_LSM", "MODULE_SIG",
        ]);
        put(true, &["INIT_STACK_NONE"]);
        c.push(Change { symbol: "LSM", value: "\"landlock,yama,bpf\"".into() });
    }
    // The kernel's own minimum with SMP is 2.
    c.push(Change { symbol: "NR_CPUS", value: set.cpus.unwrap_or(scan.cpu.threads).max(2).to_string() });
    c.push(Change { symbol: "LOCALVERSION", value: "\"\"".into() });
    c.push(Change { symbol: "DEFAULT_HOSTNAME", value: "\"(none)\"".into() });
    (c, notes)
}

/// Link-time optimization, which Kconfig only offers when it's asked with clang.
pub fn lto(set: &Settings) -> Vec<Change> {
    if set.compiler == Compiler::Gcc {
        return vec![];
    }
    let chosen = match set.lto {
        Lto::Full => "LTO_CLANG_FULL",
        Lto::Thin => "LTO_CLANG_THIN",
        Lto::Off => "LTO_NONE",
    };
    ["LTO_NONE", "LTO_CLANG_FULL", "LTO_CLANG_THIN"].into_iter().map(|s| Change { symbol: s, value: if s == chosen { "y" } else { "n" }.into() }).collect()
}

/// Write changes into a finished .config as they are, for the build's own
/// `make olddefconfig` to take.
pub fn force(text: &str, changes: &[Change]) -> String {
    let named = |l: &str| changes.iter().any(|c| l.starts_with(&format!("CONFIG_{}=", c.symbol)) || l == format!("# CONFIG_{} is not set", c.symbol));
    let mut out: String = text.lines().filter(|l| !named(l)).map(|l| format!("{l}\n")).collect();
    for c in changes {
        out += &if c.value == "n" { format!("# CONFIG_{} is not set\n", c.symbol) } else { format!("CONFIG_{}={}\n", c.symbol, c.value) };
    }
    out
}

/// Make the changes, except that nothing a wanted module needs is turned off.
pub fn apply(cfg: &mut DotConfig, changes: &[Change], keep: &BTreeSet<String>) {
    for c in changes {
        if c.value != "n" || !keep.contains(c.symbol) {
            cfg.set(c.symbol, &c.value);
        }
    }
}

/// The changes Kconfig didn't take.
pub fn refused<'a>(cfg: &DotConfig, changes: &'a [Change], keep: &BTreeSet<String>) -> Vec<&'a Change> {
    let mut last: Vec<&Change> = vec![];
    for c in changes {
        last.retain(|l| l.symbol != c.symbol);
        last.push(c);
    }
    last.retain(|c| match c.value.as_str() {
        "n" => cfg.on(c.symbol) && !keep.contains(c.symbol),
        v => cfg.raw(c.symbol) != Some(v),
    });
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planned(set: &str, vendor: &str, guest: bool) -> DotConfig {
        let mut scan = Scan::default();
        scan.cpu.vendor = vendor.into();
        scan.cpu.threads = 12;
        scan.cpu.nodes = 1;
        scan.cpu.guest = guest;
        let mut cfg = DotConfig::parse("CONFIG_ARCH_HAS_PREEMPT_LAZY=y\nCONFIG_HYPERVISOR_GUEST=y\nCONFIG_CPU_SUP_AMD=y\nCONFIG_CPU_SUP_INTEL=y\n");
        let (changes, _) = plan(&Settings::parse(set).unwrap(), &scan, &cfg);
        apply(&mut cfg, &changes, &BTreeSet::from(["PINCTRL_AMD".into()]));
        apply(&mut cfg, &lto(&Settings::parse(set).unwrap()), &BTreeSet::new());
        cfg
    }

    #[test]
    fn desktop_on_intel() {
        let c = planned("", "GenuineIntel", false);
        assert!(c.on("HZ_1000") && !c.on("HZ_250") && c.on("PREEMPT") && c.on("LTO_CLANG_FULL"));
        assert!(!c.on("CPU_SUP_AMD") && c.on("CPU_SUP_INTEL") && !c.on("HYPERVISOR_GUEST"));
        assert_eq!(c.raw("NR_CPUS"), Some("12"));
        assert_eq!(c.raw("CPU_MITIGATIONS"), None);
        // Wanted by a scanned module, so not turned off with the rest of AMD's.
        assert_eq!(c.raw("PINCTRL_AMD"), None);
    }

    #[test]
    fn never_drops_what_the_machine_runs_on() {
        assert!(planned("", "GenuineIntel", true).on("HYPERVISOR_GUEST"));
        let c = planned("", "AuthenticAMD", false);
        assert!(c.on("CPU_SUP_AMD") && !c.on("CPU_SUP_INTEL"));
        let c = planned("", "SomethingNew", false);
        assert!(c.on("CPU_SUP_AMD") && c.on("CPU_SUP_INTEL"));
    }

    #[test]
    fn preemption_a_kernel_lacks_becomes_lazy() {
        let c = planned("profile = \"server\"", "GenuineIntel", false);
        assert!(c.on("PREEMPT_LAZY") && !c.on("PREEMPT_VOLUNTARY"));
    }

    #[test]
    fn lto_can_be_written_without_clang() {
        let t = force("CONFIG_A=y\nCONFIG_LTO_NONE=y\n", &lto(&Settings::parse("lto = \"thin\"").unwrap()));
        assert_eq!(t, "CONFIG_A=y\n# CONFIG_LTO_NONE is not set\n# CONFIG_LTO_CLANG_FULL is not set\nCONFIG_LTO_CLANG_THIN=y\n");
        assert!(lto(&Settings::parse("compiler = \"gcc\"").unwrap()).is_empty());
    }

    #[test]
    fn refusals_are_noticed() {
        let changes = [Change { symbol: "A", value: "n".into() }, Change { symbol: "A", value: "y".into() }, Change { symbol: "B", value: "n".into() }];
        let names = |t: &str| refused(&DotConfig::parse(t), &changes, &BTreeSet::new()).iter().map(|c| c.symbol).collect::<Vec<_>>();
        assert!(names("CONFIG_A=y\n").is_empty());
        assert_eq!(names("CONFIG_B=y\n"), ["A", "B"]);
    }
}

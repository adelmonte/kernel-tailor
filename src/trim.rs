//! Which modules of the full configuration stay: the wanted ones and
//! everything they need. The rest are turned off.

use crate::alias::normal;
use crate::dotconfig::{DotConfig, Tri};
use crate::kconfig::{Entry, Expr, Kconfig};
use crate::makefile::Makefiles;
use std::collections::{BTreeMap, BTreeSet};

const KEEP_LIST: &str = include_str!("../data/keep.list");

/// A module (or symbol) the kernel must have.
#[derive(Clone, Debug, PartialEq)]
pub struct Want {
    /// The module's name, or the symbol's for one asked for by symbol.
    pub name: String,
    /// Any of these, on, provides it.
    pub symbols: BTreeSet<String>,
    /// Without it the scanned machine may not reach its root filesystem.
    pub boot: bool,
    pub why: String,
}

/// The names in a list file: one to a line, `#` starts a comment.
pub fn names(text: &str) -> Vec<String> {
    text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// A module to look for, before the kernel's Makefiles are asked.
pub struct Candidate {
    pub name: String,
    pub dir: String,
    pub boot: bool,
    pub why: String,
    /// Fail when the kernel source doesn't have it.
    pub must_exist: bool,
}

pub fn always_kept() -> Vec<Candidate> {
    names(KEEP_LIST)
        .into_iter()
        .map(|name| Candidate { name, dir: String::new(), boot: false, why: "always kept".into(), must_exist: false })
        .collect()
}

/// Find each candidate's symbols. Also returns the ones the source doesn't have.
pub fn resolve(candidates: Vec<Candidate>, makefiles: &Makefiles, kconfig: &Kconfig) -> (Vec<Want>, Vec<Candidate>) {
    let mut wants: BTreeMap<String, Want> = BTreeMap::new();
    let mut unknown = vec![];
    for c in candidates {
        let is_symbol = c.name.chars().all(|x| x.is_ascii_uppercase() || x.is_ascii_digit() || x == '_');
        let (name, symbols) = if is_symbol {
            (c.name.clone(), kconfig.entries.contains_key(&c.name).then(|| BTreeSet::from([c.name.clone()])))
        } else {
            (normal(&c.name), makefiles.symbols(&normal(&c.name), &c.dir))
        };
        let Some(symbols) = symbols else {
            unknown.push(c);
            continue;
        };
        wants
            .entry(name.clone())
            .and_modify(|w| w.boot |= c.boot)
            .or_insert(Want { name, symbols, boot: c.boot, why: c.why });
    }
    (wants.into_values().collect(), unknown)
}

/// What `follow` leaves for later: it depends on what else is kept.
#[derive(Default, Clone)]
struct Later {
    /// Symbols without a prompt, on only when something selects them.
    unselected: Vec<String>,
    /// `select X if Y` of kept symbols.
    conditional: Vec<(String, Expr)>,
}

/// Every symbol the wanted ones need, themselves included.
pub fn closure(wants: &[Want], full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>) -> BTreeSet<String> {
    let mut keep = BTreeSet::new();
    let mut later = Later::default();
    for w in wants {
        for s in chosen(w, full) {
            follow(s, full, kconfig, dropped, &mut keep, &mut later);
        }
    }
    loop {
        while let Some(sym) = later.unselected.pop() {
            if let Some((k, l)) = smallest_selector(&sym, full, kconfig, dropped, &keep, &later) {
                (keep, later) = (k, l);
            }
        }
        // A conditional select only counts when its condition is still true in
        // the trimmed configuration.
        let mut trimmed = full.clone();
        for m in full.modules().filter(|m| !keep.contains(*m)) {
            trimmed.set(m, "n");
        }
        let (now, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut later.conditional).into_iter().partition(|(_, when)| when.eval(&trimmed) != Tri::N);
        later.conditional = rest;
        let before = keep.len();
        for (target, _) in now {
            follow_selected(target, full, kconfig, dropped, &mut keep, &mut later);
        }
        if keep.len() == before && later.unselected.is_empty() {
            return keep;
        }
    }
}

/// Keep, of what selects `sym`, the one that brings in the least, with what
/// its `select ... if` asks for.
fn smallest_selector(sym: &str, full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>, keep: &BTreeSet<String>, later: &Later) -> Option<(BTreeSet<String>, Later)> {
    let mut best: Option<(usize, BTreeSet<String>, Later)> = None;
    for by in kconfig.selected_by.get(sym).into_iter().flatten() {
        if dropped.contains(by) || !(full.on(by) || keep.contains(by)) {
            continue;
        }
        for (_, when) in kconfig.of(by).iter().flat_map(|e| &e.selects).filter(|(s, when)| s == sym && when.eval(full) != Tri::N) {
            let (mut with, mut more) = (keep.clone(), later.clone());
            // One that is built in stays on by itself, and may yet be tuned off.
            if full.tri(by) != Tri::Y {
                follow(by, full, kconfig, dropped, &mut with, &mut more);
            }
            let mut needs = vec![];
            when.needs(full, &mut needs);
            for n in &needs {
                follow(n, full, kconfig, dropped, &mut with, &mut more);
            }
            let cost = with.iter().filter(|k| full.tri(k) != Tri::Y).count() + more.unselected.len();
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, with, more));
            }
        }
    }
    best.map(|(_, k, l)| (k, l))
}

/// The symbols of a wanted module to keep: those the full configuration has on,
/// or all of them when it has none.
fn chosen<'a>(w: &'a Want, full: &DotConfig) -> Vec<&'a String> {
    let on: Vec<&String> = w.symbols.iter().filter(|s| full.on(s)).collect();
    if on.is_empty() { w.symbols.iter().collect() } else { on }
}

/// Keep a symbol and all it depends on or selects.
fn follow(sym: &str, full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>, keep: &mut BTreeSet<String>, later: &mut Later) {
    follow_all(vec![(sym.into(), false)], full, kconfig, dropped, keep, later)
}

/// The same for one that a kept symbol selects, so no selector is looked for.
fn follow_selected(sym: String, full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>, keep: &mut BTreeSet<String>, later: &mut Later) {
    follow_all(vec![(sym, true)], full, kconfig, dropped, keep, later)
}

fn follow_all(mut queue: Vec<(String, bool)>, full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>, keep: &mut BTreeSet<String>, later: &mut Later) {
    while let Some((s, selected)) = queue.pop() {
        let entries = kconfig.of(&s);
        if entries.is_empty() || dropped.contains(&s) || !keep.insert(s.clone()) {
            continue;
        }
        // Of several entries, the ones that hold in the full configuration.
        let holds: Vec<&Entry> = entries.iter().filter(|e| e.depends.eval(full) != Tri::N).collect();
        for e in if holds.is_empty() { entries.iter().collect() } else { holds } {
            let mut needs = vec![];
            e.depends.needs(full, &mut needs);
            queue.extend(needs.into_iter().map(|n| (n, false)));
            for (target, when) in &e.selects {
                match when {
                    Expr::Const(Tri::N) => {}
                    Expr::Const(_) => queue.push((target.clone(), true)),
                    _ => later.conditional.push((target.clone(), when.clone())),
                }
            }
        }
        if !selected && !kconfig.settable(&s, full) && !entries.iter().any(|e| e.default) {
            later.unselected.push(s);
        }
    }
}

/// Keep all that a lost module's symbols mention, however indirectly, that the
/// full configuration has on.
pub fn widen(w: &Want, full: &DotConfig, kconfig: &Kconfig, dropped: &BTreeSet<String>, keep: &mut BTreeSet<String>) {
    let mut queue: Vec<String> = w.symbols.iter().cloned().collect();
    let mut seen = BTreeSet::new();
    while let Some(s) = queue.pop() {
        if !seen.insert(s.clone()) || dropped.contains(&s) {
            continue;
        }
        for e in kconfig.of(&s) {
            e.depends.symbols(&mut queue);
        }
        if !kconfig.settable(&s, full) {
            queue.extend(kconfig.selected_by.get(&s).into_iter().flatten().filter(|b| full.on(b)).cloned());
        }
        if full.on(&s) {
            keep.insert(s);
        }
    }
}

/// Turn off every module outside `keep` and on every one in it. Returns what
/// was turned off.
pub fn trim(cfg: &mut DotConfig, keep: &BTreeSet<String>, kconfig: &Kconfig) -> Vec<String> {
    let off: Vec<String> = cfg.modules().filter(|s| !keep.contains(*s)).map(String::from).collect();
    for s in &off {
        cfg.set(s, "n");
    }
    for s in keep {
        // Kconfig ignores an m on a yes-or-no option.
        if !cfg.on(s) {
            cfg.set(s, if kconfig.of(s).iter().any(|e| e.tristate) { "m" } else { "y" });
        }
    }
    off
}

/// The wanted modules a configuration would not build, less the dropped ones.
pub fn missing<'a>(wants: &'a [Want], cfg: &DotConfig, dropped: &BTreeSet<String>) -> Vec<&'a Want> {
    wants
        .iter()
        .filter(|w| !w.symbols.iter().any(|s| cfg.on(s)))
        .filter(|w| w.boot || !w.symbols.iter().all(|s| dropped.contains(s)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{kconfig, makefile};

    const KCONFIG: &str = "\
config MODULES\n\tbool \"m\"\n\
config NET\n\tbool \"net\"\n\
config WLAN_LIB\n\ttristate \"lib\"\n\
config WIFI\n\ttristate \"wifi\"\n\tdepends on NET && WLAN_LIB\n\tselect CRC\n\
config CRC\n\ttristate\n\
config OTHER\n\ttristate \"other\"\n\tselect CRC\n\
config LED\n\ttristate\n\
config BIG\n\ttristate \"big\"\n\tdepends on OTHER && WLAN_LIB\n\tselect LED\n\
config SMALL\n\ttristate \"small\"\n\tselect LED\n\
config XFS\n\ttristate \"xfs\"\n";
    const MAKEFILE: &str = "\
obj-$(CONFIG_WIFI) += wifi.o\nobj-$(CONFIG_LED) += led.o\nobj-$(CONFIG_OTHER) += other.o\n\
obj-$(CONFIG_XFS) += xfs.o\nobj-$(CONFIG_CRC) += crc.o\n";
    const FULL: &str = "CONFIG_MODULES=y\nCONFIG_NET=y\nCONFIG_WLAN_LIB=m\nCONFIG_WIFI=m\nCONFIG_CRC=m\nCONFIG_OTHER=m\nCONFIG_LED=m\nCONFIG_BIG=m\nCONFIG_SMALL=m\nCONFIG_XFS=m\n";

    fn wants(names: &[&str]) -> (Vec<Want>, Vec<Candidate>) {
        let c = names
            .iter()
            .map(|n| Candidate { name: n.to_string(), dir: String::new(), boot: *n == "xfs", why: "test".into(), must_exist: true })
            .collect();
        resolve(c, &makefile::tests::from(&[("d", MAKEFILE)]), &kconfig::tests::from(KCONFIG))
    }

    fn kept(names: &[&str]) -> DotConfig {
        let k = kconfig::tests::from(KCONFIG);
        let mut cfg = DotConfig::parse(FULL);
        let keep = closure(&wants(names).0, &cfg, &k, &BTreeSet::new());
        trim(&mut cfg, &keep, &k);
        cfg
    }

    #[test]
    fn keeps_what_a_module_needs_and_nothing_else() {
        let c = kept(&["wifi"]);
        assert!(c.on("WIFI") && c.on("WLAN_LIB") && c.on("CRC") && c.on("NET"));
        assert!(!c.on("OTHER") && !c.on("BIG") && !c.on("SMALL") && !c.on("XFS"));
    }

    #[test]
    fn a_symbol_without_a_prompt_keeps_its_smallest_selector() {
        let c = kept(&["led"]);
        assert!(c.on("LED") && c.on("SMALL"));
        assert!(!c.on("BIG") && !c.on("OTHER"));
    }

    #[test]
    fn a_conditional_select_keeps_its_condition() {
        // As SND_CTL_LED is in the kernel: two steps away from anything to choose.
        let k = kconfig::tests::from(
            "config LED\n\ttristate\nconfig HAS_LEDS\n\tbool\nconfig GENERIC\n\ttristate \"g\"\n\tselect LED if HAS_LEDS\n\
             config CODEC\n\ttristate \"c\"\n\tselect GENERIC\n\tselect HAS_LEDS\n",
        );
        let full = DotConfig::parse("CONFIG_LED=m\nCONFIG_HAS_LEDS=y\nCONFIG_GENERIC=m\nCONFIG_CODEC=m\n");
        assert!(closure(&wants(&["led"]).0, &full, &k, &BTreeSet::new()).contains("CODEC"));
    }

    #[test]
    fn a_conditional_select_counts_when_its_condition_is_kept() {
        let k = kconfig::tests::from(
            "config WIFI\n\ttristate \"w\"\n\tselect HELPER if EXTRA\nconfig HELPER\n\ttristate \"h\"\n\tdepends on NUMA\nconfig NUMA\n\tbool \"n\"\nconfig EXTRA\n\ttristate \"e\"\n",
        );
        let full = DotConfig::parse("CONFIG_WIFI=m\nCONFIG_HELPER=m\nCONFIG_NUMA=y\nCONFIG_EXTRA=m\n");
        assert!(!closure(&wants(&["wifi"]).0, &full, &k, &BTreeSet::new()).contains("NUMA"));
        let mut both = wants(&["wifi"]).0;
        both.push(Want { name: "e".into(), symbols: BTreeSet::from(["EXTRA".into()]), boot: false, why: String::new() });
        assert!(closure(&both, &full, &k, &BTreeSet::new()).contains("NUMA"));
    }

    #[test]
    fn a_select_that_only_goes_with_an_option_does_not_keep_the_option() {
        let k = kconfig::tests::from(
            "config WIFI\n\ttristate \"w\"\n\tselect MEMINFO if NUMA\nconfig MEMINFO\n\tbool\nconfig NUMA\n\tbool \"n\"\n",
        );
        let full = DotConfig::parse("CONFIG_WIFI=m\nCONFIG_MEMINFO=y\nCONFIG_NUMA=y\n");
        assert!(!closure(&wants(&["wifi"]).0, &full, &k, &BTreeSet::new()).contains("NUMA"));
    }

    #[test]
    fn a_built_in_selector_is_not_pinned() {
        let k = kconfig::tests::from("config LED\n\ttristate\nconfig NUMA\n\tbool \"n\"\n\tselect LED\nconfig SMALL\n\ttristate \"s\"\n\tselect LED\n");
        let keep = closure(&wants(&["led"]).0, &DotConfig::parse("CONFIG_LED=y\nCONFIG_NUMA=y\nCONFIG_SMALL=m\n"), &k, &BTreeSet::new());
        assert_eq!(keep.into_iter().collect::<Vec<_>>(), ["LED"]);
    }

    #[test]
    fn missing_names_what_is_off() {
        let (w, _) = wants(&["wifi", "xfs"]);
        let mut c = kept(&["wifi", "xfs"]);
        assert!(missing(&w, &c, &BTreeSet::new()).is_empty());
        c.set("WIFI", "n");
        c.set("XFS", "n");
        let gone = |d: &[&str]| missing(&w, &c, &d.iter().map(|s| s.to_string()).collect()).iter().map(|w| w.name.clone()).collect::<Vec<_>>();
        assert_eq!(gone(&[]), ["wifi", "xfs"]);
        // Dropping by hand is allowed, but never what the machine boots from.
        assert_eq!(gone(&["WIFI", "XFS"]), ["xfs"]);
    }

    #[test]
    fn a_wanted_module_the_full_configuration_lacks_is_turned_on() {
        let k = kconfig::tests::from(KCONFIG);
        let mut cfg = DotConfig::parse("CONFIG_OTHER=m\n");
        let keep = closure(&wants(&["wifi"]).0, &cfg, &k, &BTreeSet::new());
        trim(&mut cfg, &keep, &k);
        assert_eq!((cfg.raw("NET"), cfg.raw("WIFI"), cfg.raw("WLAN_LIB")), (Some("y"), Some("m"), Some("m")));
        assert!(!cfg.on("OTHER"));
    }

    #[test]
    fn unknown_modules_are_told_apart() {
        let (w, unknown) = wants(&["wifi", "no-such"]);
        assert_eq!((w.len(), unknown.len()), (1, 1));
        assert_eq!(unknown[0].name, "no-such");
    }

    #[test]
    fn the_keep_list_covers_booting_and_rescue() {
        let l = names(KEEP_LIST);
        for m in ["nvme", "ahci", "sd_mod", "usb_storage", "dm_crypt", "ext4", "btrfs", "xfs", "vfat", "nls_cp437", "nls_iso8859_1", "usbhid", "hid_generic", "loop", "overlay", "tun"] {
            assert!(l.iter().any(|x| x == m), "{m}");
        }
    }
}

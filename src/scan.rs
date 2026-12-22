//! What this machine uses, read from /proc and /sys and added to a record.

use crate::alias::{Aliases, normal};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FILE: &str = "scan.toml";

/// The record. Lists only grow from scan to scan; the CPU and the boot disk
/// are the last scan's.
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Scan {
    pub scans: u32,
    /// The kernels that were running.
    pub kernels: BTreeSet<String>,
    /// Kernels whose modules.alias the devices were looked up in.
    pub alias_tables: BTreeSet<String>,
    /// Loaded modules built outside the kernel source.
    pub out_of_tree: BTreeSet<String>,
    /// Filesystems mounted or in fstab.
    pub filesystems: BTreeSet<String>,
    /// Devices no known module drives.
    pub unmatched: BTreeSet<String>,
    pub cpu: Cpu,
    pub boot: Boot,
    pub firmware: Firmware,
    pub modules: BTreeMap<String, Module>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Cpu {
    pub vendor: String,
    pub model: String,
    pub threads: u32,
    pub nodes: u32,
    /// The scan ran inside a virtual machine.
    pub guest: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Boot {
    pub efi: bool,
    pub root_filesystem: String,
    /// The drivers from the root filesystem down to the disk's controller.
    pub modules: BTreeSet<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Firmware {
    /// How files in /lib/firmware are compressed: zst, xz.
    pub compression: BTreeSet<String>,
    /// Files there that the loaded modules can ask for.
    pub files: BTreeSet<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Module {
    /// Its directory in the kernel source, when known.
    pub dir: String,
    /// What put it on the list first.
    pub why: String,
}

impl Scan {
    pub fn load(state: &Path) -> Result<Scan> {
        let path = state.join(FILE);
        let text = fs::read_to_string(&path).with_context(|| format!("no scan in {}: run `kernel-tailor scan` first", path.display()))?;
        toml::from_str(&text).with_context(|| format!("reading {}", path.display()))
    }

    pub fn save(&self, state: &Path) -> Result<()> {
        fs::create_dir_all(state).with_context(|| format!("creating {}", state.display()))?;
        let tmp = state.join("scan.toml.new");
        fs::write(&tmp, toml::to_string(self)?).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, state.join(FILE))?;
        Ok(())
    }

    fn want(&mut self, name: &str, why: impl Into<String>) {
        self.modules.entry(normal(name)).or_insert_with(|| Module { dir: String::new(), why: why.into() });
    }

    /// Add an earlier record to this one.
    pub fn merge(&mut self, old: Scan) {
        self.scans = old.scans + 1;
        self.kernels.extend(old.kernels);
        self.alias_tables.extend(old.alias_tables);
        self.out_of_tree.extend(old.out_of_tree);
        self.filesystems.extend(old.filesystems);
        self.unmatched.extend(old.unmatched);
        self.firmware.compression.extend(old.firmware.compression);
        self.firmware.files.extend(old.firmware.files);
        for (name, m) in old.modules {
            let new = self.modules.entry(name).or_insert_with(|| m.clone());
            if new.dir.is_empty() {
                new.dir = m.dir;
            }
            new.why = m.why;
        }
    }
}

/// Look at the machine once.
pub fn now() -> Result<Scan> {
    let mut s = Scan { scans: 1, cpu: cpu()?, ..Default::default() };
    let release = read("/proc/sys/kernel/osrelease");
    s.kernels.insert(release.clone());
    loaded(&mut s);
    let kernels = module_dirs();
    devices(&mut s, &kernels);
    crypto(&mut s);
    filesystems(&mut s);
    disks(&mut s);
    // Modules and what they load with them, by the running kernel's lists, or
    // the others' when its own are gone (it was replaced by an update).
    let mut dirs: Vec<&PathBuf> = kernels.iter().collect();
    dirs.sort_by_key(|d| !d.ends_with(&release));
    for d in &dirs {
        dependencies(&mut s, d);
    }
    firmware(&mut s, dirs.first().and_then(|d| d.file_name()).and_then(|n| n.to_str()));
    s.boot.efi = Path::new("/sys/firmware/efi").exists();
    Ok(s)
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap_or_default().trim().to_string()
}

fn list(path: impl AsRef<Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(path).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

fn base(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_string()
}

fn module_dirs() -> Vec<PathBuf> {
    list("/lib/modules").into_iter().filter(|d| d.join("modules.dep").exists()).collect()
}

fn cpu() -> Result<Cpu> {
    let info = fs::read_to_string("/proc/cpuinfo").context("reading /proc/cpuinfo")?;
    let field = |k: &str| info.lines().find(|l| l.split(':').next().is_some_and(|x| x.trim() == k)).and_then(|l| l.split_once(':')).map(|x| x.1.trim().to_string()).unwrap_or_default();
    let count = |list: &str| highest(&read(list)).map(|n| n + 1);
    Ok(Cpu {
        vendor: field("vendor_id"),
        model: field("model name"),
        // Offline ones count: they can be switched on.
        threads: count("/sys/devices/system/cpu/present").unwrap_or(info.lines().filter(|l| l.starts_with("processor")).count() as u32),
        nodes: count("/sys/devices/system/node/online").unwrap_or(1),
        guest: field("flags").split_whitespace().any(|f| f == "hypervisor"),
    })
}

/// The last number of a kernel list such as `0-3,8-15`.
fn highest(list: &str) -> Option<u32> {
    list.split([',', '-']).filter_map(|n| n.trim().parse().ok()).max()
}

fn loaded(s: &mut Scan) {
    for line in read("/proc/modules").lines() {
        let name = line.split_whitespace().next().unwrap_or("");
        if read(format!("/sys/module/{name}/taint")).contains('O') {
            s.out_of_tree.insert(name.into());
        } else {
            s.want(name, "loaded");
        }
    }
}

/// Every device's driver, and every module that says it drives the device:
/// the one in use now may not be the only one needed.
fn devices(s: &mut Scan, kernels: &[PathBuf]) {
    let mut aliases = Aliases::default();
    for d in kernels {
        aliases.add_dir(d);
        s.alias_tables.insert(base(d));
    }
    let mut found = BTreeSet::new();
    walk(Path::new("/sys/devices"), &mut found);
    for alias in found {
        let modules: Vec<String> = aliases.matches(&alias).into_iter().map(String::from).collect();
        if modules.is_empty() && !aliases.is_empty() && ["pci:", "usb:", "hid:", "sdw:"].iter().any(|b| alias.starts_with(b)) {
            s.unmatched.insert(alias.clone());
        }
        for m in modules {
            if !s.out_of_tree.contains(&m) {
                // The DMI and CPU strings are long and say nothing more.
                s.want(&m, format!("device {}", alias.split(',').next().unwrap_or("").chars().take(60).collect::<String>()));
            }
        }
    }
    for bus in list("/sys/bus") {
        for dev in list(bus.join("devices")) {
            if let Some(m) = driver_module(&dev) {
                s.want(&m, format!("drives {}", base(&dev)));
            }
        }
    }
}

fn walk(dir: &Path, found: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            walk(&e.path(), found);
        } else if e.file_name() == "modalias" {
            found.insert(read(e.path()));
        }
    }
    found.remove("");
}

/// The in-tree module behind a device's driver, built in or not.
fn driver_module(dev: &Path) -> Option<String> {
    let m = base(&fs::canonicalize(dev.join("driver/module")).ok()?);
    (!read(format!("/sys/module/{m}/taint")).contains('O')).then_some(m)
}

fn crypto(s: &mut Scan) {
    for line in read("/proc/crypto").lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim() == "module"
            && v.trim() != "kernel"
            && !s.out_of_tree.contains(&normal(v.trim()))
        {
            s.want(v.trim(), "crypto in use");
        }
    }
}

/// The module for a filesystem type; None for the kernel's own.
fn filesystem_module(kind: &str) -> Option<&str> {
    match kind {
        "ext2" | "ext3" => Some("ext4"),
        "fuseblk" => Some("fuse"),
        k if k.starts_with("fuse.") => Some("fuse"),
        "ntfs" => Some("ntfs3"),
        "nfs4" => Some("nfsv4"),
        "smb3" => Some("cifs"),
        "iso9660" => Some("isofs"),
        "autofs" | "none" | "swap" | "auto" | "bind" => None,
        "overlay" | "fuse" | "nfs" | "cifs" | "9p" | "virtiofs" | "ceph" | "efivarfs" | "configfs" => Some(kind),
        k if read("/proc/filesystems").lines().any(|l| l.strip_prefix("nodev").is_some_and(|n| n.trim() == k)) => None,
        k => Some(k),
    }
}

fn filesystems(s: &mut Scan) {
    let mut kinds = BTreeSet::new();
    for m in mounts() {
        if m.target == "/" {
            s.boot.root_filesystem = m.kind.clone();
        }
        kinds.insert(m.kind);
    }
    for line in names_of_fstab() {
        kinds.insert(line);
    }
    for k in kinds {
        if let Some(m) = filesystem_module(&k) {
            let m = m.to_string();
            s.want(&m, format!("filesystem {k}"));
            s.filesystems.insert(k);
        }
    }
}

fn names_of_fstab() -> Vec<String> {
    read("/etc/fstab").lines().filter(|l| !l.trim_start().starts_with('#')).filter_map(|l| l.split_whitespace().nth(2)).flat_map(|k| k.split(',')).map(String::from).collect()
}

struct Mount {
    target: String,
    kind: String,
    source: String,
}

fn mounts() -> Vec<Mount> {
    read("/proc/self/mountinfo")
        .lines()
        .filter_map(|l| {
            let (left, right) = l.split_once(" - ")?;
            let mut r = right.split_whitespace();
            Some(Mount { target: left.split_whitespace().nth(4)?.into(), kind: r.next()?.into(), source: r.next()?.into() })
        })
        .collect()
}

/// The drivers under every disk; the root filesystem's go in `boot`.
fn disks(s: &mut Scan) {
    for dev in list("/sys/block") {
        let mut chain = BTreeSet::new();
        under(&base(&dev), &mut chain);
        for m in chain {
            s.want(&m, format!("disk {}", base(&dev)));
        }
    }
    let Some(root) = mounts().into_iter().rfind(|m| m.target == "/") else { return };
    let mut chain = BTreeSet::new();
    chain.extend(filesystem_module(&root.kind).map(normal));
    if let Ok(dev) = fs::canonicalize(&root.source) {
        under(&base(&dev), &mut chain);
    }
    for m in &chain {
        s.want(m, "root filesystem");
    }
    s.boot.modules = chain;
}

/// The modules a block device stands on, through device-mapper, RAID and
/// partitions down to the controller.
fn under(name: &str, out: &mut BTreeSet<String>) {
    let class = Path::new("/sys/class/block").join(name);
    let Ok(real) = fs::canonicalize(&class) else { return };
    let uuid = read(real.join("dm/uuid"));
    if real.join("dm").exists() {
        out.insert("dm_mod".into());
        if uuid.starts_with("CRYPT-") {
            out.insert("dm_crypt".into());
        }
    }
    let level = read(real.join("md/level"));
    if !level.is_empty() {
        out.insert("md_mod".into());
        out.insert(match level.as_str() {
            "raid4" | "raid5" | "raid6" => "raid456".into(),
            other => other.to_string(),
        });
    }
    if name.starts_with("loop") {
        out.insert("loop".into());
    }
    for slave in list(real.join("slaves")) {
        under(&base(&slave), out);
    }
    // An NVMe disk can hang off a virtual subsystem instead of its controller.
    let mut paths = vec![real];
    if let Some(n) = name.strip_prefix("nvme") {
        let n: String = n.chars().take_while(char::is_ascii_digit).collect();
        paths.extend(fs::canonicalize(format!("/sys/class/nvme/nvme{n}")));
    }
    for path in paths {
        for dir in path.ancestors().take_while(|d| *d != Path::new("/sys/devices")) {
            // The disk drivers don't link to a module when built in.
            let driver = fs::canonicalize(dir.join("driver")).map(|d| base(&d)).unwrap_or_default();
            let named = match driver.as_str() {
                "sd" => Some("sd_mod".to_string()),
                "sr" => Some("sr_mod".to_string()),
                "mmcblk" => Some("mmc_block".to_string()),
                _ => driver_module(dir).map(|m| normal(&m)),
            };
            out.extend(named);
        }
    }
}

/// Fill in where modules live, and add what the listed ones depend on.
fn dependencies(s: &mut Scan, dir: &Path) {
    let dep = fs::read_to_string(dir.join("modules.dep")).unwrap_or_default();
    let mut needs: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for line in dep.lines() {
        if let Some((path, deps)) = line.split_once(':') {
            needs.insert(module_name(path), (source_dir(path), deps.split_whitespace().map(module_name).collect()));
        }
    }
    let soft = fs::read_to_string(dir.join("modules.softdep")).unwrap_or_default();
    for line in soft.lines() {
        let mut w = line.split_whitespace();
        if let (Some("softdep"), Some(name)) = (w.next(), w.next())
            && let Some((_, deps)) = needs.get_mut(&normal(name))
        {
            deps.extend(w.filter(|x| !x.ends_with(':')).map(normal));
        }
    }
    let builtin = fs::read_to_string(dir.join("modules.builtin")).unwrap_or_default();
    for path in builtin.lines() {
        needs.entry(module_name(path)).or_insert((source_dir(path), vec![]));
    }
    let mut queue: Vec<String> = s.modules.keys().cloned().collect();
    let mut seen = BTreeSet::new();
    while let Some(m) = queue.pop() {
        let Some((place, deps)) = needs.get(&m) else { continue };
        if !seen.insert(m.clone()) {
            continue;
        }
        if place.starts_with("updates") || place.starts_with("extra") {
            // An out-of-tree copy; the kernel may have one of its own too.
            continue;
        }
        let entry = s.modules.entry(m.clone()).or_default();
        if entry.dir.is_empty() {
            entry.dir = place.clone();
        }
        for d in deps.iter().filter(|d| needs.contains_key(*d)) {
            s.want(d, format!("needed by {m}"));
            queue.push(d.clone());
        }
    }
}

fn module_name(path: &str) -> String {
    normal(path.rsplit('/').next().unwrap_or("").split(".ko").next().unwrap_or(""))
}

/// kernel/drivers/nvme/host/nvme.ko.zst -> drivers/nvme/host
fn source_dir(path: &str) -> String {
    let dir = path.rsplit_once('/').map(|x| x.0).unwrap_or("");
    dir.strip_prefix("kernel/").unwrap_or(dir).into()
}

fn firmware(s: &mut Scan, kernel: Option<&str>) {
    let root = Path::new("/lib/firmware");
    let Some(kernel) = kernel else { return };
    let Ok(out) = Command::new("modinfo").args(["-k", kernel, "-F", "firmware"]).args(s.modules.iter().filter(|(_, m)| m.why == "loaded").map(|(n, _)| n)).output() else { return };
    for name in String::from_utf8_lossy(&out.stdout).lines() {
        for (suffix, kind) in [("", ""), (".zst", "zst"), (".xz", "xz")] {
            if !name.contains('*') && root.join(format!("{name}{suffix}")).exists() {
                s.firmware.files.insert(name.into());
                if !kind.is_empty() {
                    s.firmware.compression.insert(kind.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_lists() {
        assert_eq!(module_name("kernel/drivers/nvme/host/nvme-core.ko.zst"), "nvme_core");
        assert_eq!(source_dir("kernel/drivers/nvme/host/nvme-core.ko"), "drivers/nvme/host");
        assert_eq!(source_dir("updates/nvidia.ko"), "updates");
        assert_eq!((highest("0-15"), highest("0"), highest("0-3,8-11"), highest("")), (Some(15), Some(0), Some(11), None));
    }

    #[test]
    fn merging_only_adds() {
        let mut old = Scan { scans: 2, ..Default::default() };
        old.want("usb-storage", "loaded");
        old.cpu.threads = 4;
        let mut new = Scan { scans: 1, ..Default::default() };
        new.want("nvme", "loaded");
        new.cpu.threads = 16;
        new.merge(old);
        assert_eq!(new.scans, 3);
        assert_eq!(new.cpu.threads, 16);
        assert!(new.modules.contains_key("usb_storage") && new.modules.contains_key("nvme"));
    }

    #[test]
    fn a_record_survives_the_disk() {
        let mut s = Scan::default();
        s.want("nvme", "root filesystem");
        s.boot.modules.insert("nvme".into());
        let back: Scan = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.modules["nvme"].why, "root filesystem");
        assert!(back.boot.modules.contains("nvme"));
    }
}

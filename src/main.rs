//! kernel-tailor — a kernel configuration and build file for one machine,
//! made from what that machine uses. See README.md.

mod alias;
mod check;
mod dotconfig;
mod kconfig;
mod makefile;
mod package;
mod scan;
mod settings;
mod source;
mod trim;
mod tune;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use dotconfig::DotConfig;
use kconfig::Kconfig;
use makefile::Makefiles;
use scan::Scan;
use settings::{Compiler, Settings};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const GENERIC: &str = "/usr/share/kernel-tailor/generic.config";

#[derive(Parser)]
#[command(name = "kernel-tailor", version, about = "Builds a kernel for one machine from what that machine uses")]
struct Cli {
    /// Settings file (missing: all defaults)
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Where scans are recorded
    #[arg(long, global = true, value_name = "DIR", env = "KERNEL_TAILOR_STATE", default_value = "/var/lib/kernel-tailor")]
    state: PathBuf,
    /// More modules to keep, one to a line
    #[arg(long, global = true, value_name = "FILE", default_value = "/etc/kernel-tailor/modules.extra")]
    extra: PathBuf,
    /// Where kernel sources are fetched to (default: ~/.cache/kernel-tailor)
    #[arg(long, global = true, value_name = "DIR", env = "KERNEL_TAILOR_CACHE")]
    cache: Option<PathBuf>,
    /// An unpacked kernel source to use instead of fetching one
    #[arg(long, global = true, value_name = "DIR")]
    source: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Record what this machine uses: modules, devices, disks, CPU
    ///
    /// Each scan adds to the record. Nothing on the machine is changed.
    Scan {
        /// Go on scanning, every so many seconds
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        watch: Option<u64>,
        /// Forget earlier scans
        #[arg(long)]
        reset: bool,
    },
    /// Write <name>/config for the scanned machine
    Config {
        /// The full configuration to trim
        #[arg(long, value_name = "FILE", default_value = GENERIC)]
        base: PathBuf,
        /// The kernel release (default: kernel.org's latest stable)
        #[arg(long, value_name = "VERSION", conflicts_with = "source")]
        kernel: Option<String>,
        /// Print every driver that was turned off
        #[arg(long)]
        all: bool,
    },
    /// Check a configuration against the scan; fails when anything is missing
    Check {
        /// The configuration (default: <name>/config)
        file: Option<PathBuf>,
    },
    /// Write <name>/package.build and send the directory to buildbot
    Add {
        /// Write the build file, and only print the buildbot command
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Cmd::Scan { watch, reset } = &cli.cmd {
        return do_scan(&cli.state, *watch, *reset);
    }
    let set = match &cli.config {
        Some(f) => Settings::load(f, true)?,
        None => Settings::load(Path::new("/etc/kernel-tailor.toml"), false)?,
    };
    let scan = Scan::load(&cli.state)?;
    let extra = trim::names(&std::fs::read_to_string(&cli.extra).unwrap_or_default());
    let dir = PathBuf::from(&set.name);
    let cache = match &cli.cache {
        Some(c) => std::path::absolute(c)?,
        None => cache_dir()?,
    };
    let on = On { set, scan, extra, cache, source: cli.source.map(std::path::absolute).transpose()? };
    match cli.cmd {
        Cmd::Scan { .. } => unreachable!(),
        Cmd::Config { base, kernel, all } => on.config(&dir, &base, kernel, all),
        Cmd::Check { file } => {
            let file = file.unwrap_or(dir.join("config"));
            on.check(&file).map(|_| ())
        }
        Cmd::Add { dry_run } => on.add(&dir, dry_run),
    }
}

fn cache_dir() -> Result<PathBuf> {
    let home = |v: &str| std::env::var_os(v).filter(|x| !x.is_empty()).map(PathBuf::from);
    Ok(home("XDG_CACHE_HOME").or(home("HOME").map(|h| h.join(".cache"))).context("no HOME; use --cache")?.join("kernel-tailor"))
}

fn do_scan(state: &Path, watch: Option<u64>, reset: bool) -> Result<()> {
    let mut old = if reset || !state.join("scan.toml").exists() { None } else { Some(Scan::load(state)?) };
    let mut last = None;
    loop {
        let mut s = scan::now()?;
        let new: Vec<String> = s.modules.keys().filter(|m| !old.as_ref().is_some_and(|o| o.modules.contains_key(*m))).cloned().collect();
        let first = last.is_none();
        if let Some(o) = old.take() {
            s.merge(o);
        }
        if first || !new.is_empty() {
            s.save(state)?;
        }
        if first {
            summary(&s, new.len());
        } else if !new.is_empty() {
            println!("new: {}", new.join(" "));
        }
        let Some(seconds) = watch else { return Ok(()) };
        old = Some(s);
        last = Some(());
        std::thread::sleep(std::time::Duration::from_secs(seconds));
    }
}

fn summary(s: &Scan, new: usize) {
    println!("CPU: {} ({}, {} threads)", s.cpu.model, s.cpu.vendor, s.cpu.threads);
    println!("Modules: {} ({new} new in this scan)", s.modules.len());
    println!("Boots from: {} on {}", s.boot.root_filesystem, s.boot.modules.iter().cloned().collect::<Vec<_>>().join(" "));
    if !s.out_of_tree.is_empty() {
        println!("Out of tree (not in any kernel.org kernel): {}", s.out_of_tree.iter().cloned().collect::<Vec<_>>().join(" "));
    }
    if !s.unmatched.is_empty() {
        println!("Devices no installed module drives: {}", s.unmatched.len());
    }
    let running = s.kernels.iter().any(|k| s.alias_tables.contains(k));
    if s.alias_tables.is_empty() {
        println!("note: no module lists in /lib/modules, so only loaded modules were recorded");
    } else if !running {
        println!("note: the running kernel's modules are gone from /lib/modules; devices were looked up in {}", s.alias_tables.iter().cloned().collect::<Vec<_>>().join(", "));
    }
}

struct On {
    set: Settings,
    scan: Scan,
    extra: Vec<String>,
    cache: PathBuf,
    source: Option<PathBuf>,
}

impl On {
    fn config(&self, dir: &Path, base: &Path, kernel: Option<String>, all: bool) -> Result<()> {
        let ask = source::tools(self.set.compiler)?;
        let base = DotConfig::load(base)?;
        let tree = match (&self.source, kernel) {
            (Some(s), _) => s.clone(),
            (None, Some(v)) => source::tree(&self.cache, &v)?,
            (None, None) => source::tree(&self.cache, &source::latest()?)?,
        };
        let version = source::version_of(&tree)?;
        println!("Linux {version}");
        let out = self.cache.join(format!("config-{}", std::process::id()));
        std::fs::create_dir_all(&out)?;
        let done = self.make_config(&tree, &out, &base, ask, all);
        let _ = std::fs::remove_dir_all(&out);
        let (text, report) = done?;
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("config"), text)?;
        std::fs::write(dir.join("config.required"), report.required(&self.set))?;
        println!("wrote {}", dir.join("config").display());
        verdict(&report)
    }

    fn make_config(&self, tree: &Path, out: &Path, base: &DotConfig, ask: Compiler, all: bool) -> Result<(String, check::Report)> {
        let file = out.join(".config");
        let make = |c: &DotConfig| -> Result<DotConfig> {
            std::fs::write(&file, c.text())?;
            source::olddefconfig(tree, out, ask)?;
            DotConfig::load(&file)
        };
        // The full configuration as this release and compiler have it.
        let full = make(base)?;
        let kconfig = Kconfig::read(tree)?;
        let makefiles = Makefiles::read(tree)?;
        let (wants, _) = trim::resolve(check::candidates(&self.scan, &self.set, &self.extra), &makefiles, &kconfig);
        let dropped: BTreeSet<String> = self.set.drop.iter().cloned().collect();
        let mut keep = trim::closure(&wants, &full, &kconfig, &dropped);
        let (mut changes, mut notes) = tune::plan(&self.set, &self.scan, &full);
        let lto = tune::lto(&self.set);
        let blind = ask != self.set.compiler;
        if blind {
            notes.push("clang, lld and llvm aren't all installed here: gcc was asked what a compiler can do, and the LTO choice is left for the build to take".into());
        } else {
            changes.extend(tune::lto(&self.set));
        }

        // Kconfig silently turns off what it thinks can't be: look at what came
        // out, and put back all that the lost ones mention, until nothing is lost.
        let mut round = 0;
        let (cfg, report, off) = loop {
            let mut cfg = full.clone();
            let off = trim::trim(&mut cfg, &keep, &kconfig);
            tune::apply(&mut cfg, &changes, &keep);
            for s in &self.set.drop {
                cfg.set(s, "n");
            }
            for s in &self.set.keep {
                if !cfg.on(s) && kconfig.entries.contains_key(s) {
                    cfg.set(s, "y");
                }
            }
            if self.set.boot_builtin {
                let boot: Vec<trim::Want> = wants.iter().filter(|w| w.boot).cloned().collect();
                for s in trim::closure(&boot, &full, &kconfig, &dropped) {
                    if cfg.on(&s) {
                        cfg.set(&s, "y");
                    }
                }
            }
            let cfg = make(&cfg)?;
            let report = check::run(&cfg, &self.scan, &self.set, &self.extra, &makefiles, &kconfig);
            let before = keep.len();
            round += 1;
            for (name, ..) in &report.missing {
                if let Some(w) = wants.iter().find(|w| w.name == *name) {
                    trim::widen(w, &full, &kconfig, &dropped, &mut keep);
                }
            }
            if report.missing.is_empty() || keep.len() == before || round == 5 {
                break (cfg, report, off);
            }
        };

        let off: Vec<&String> = off.iter().filter(|s| !cfg.on(s)).collect();
        println!("Drivers and other modules: {} kept, {} turned off", cfg.modules().count(), off.len());
        if all {
            for s in &off {
                println!("  {s}");
            }
        }
        println!("Changed from the generic configuration:");
        let mut shown = BTreeSet::new();
        for c in &changes {
            let (was, is) = (full.raw(c.symbol).unwrap_or("n"), cfg.raw(c.symbol).unwrap_or("n"));
            if was != is && shown.insert(c.symbol) {
                println!("  {}: {was} -> {is}", c.symbol);
            }
        }
        for w in wants.iter().filter(|w| w.boot) {
            let s = w.symbols.iter().find(|s| cfg.on(s)).map(|s| format!("{s}={}", cfg.raw(s).unwrap_or("")));
            println!("  boots from {}: {}", w.name, s.unwrap_or("missing".into()));
        }
        for n in notes {
            println!("note: {n}");
        }
        for c in tune::refused(&cfg, &changes, &keep) {
            println!("note: {}={} was asked for, but Kconfig has {} ({})", c.symbol, c.value, cfg.raw(c.symbol).unwrap_or("n"), kconfig.why_off(c.symbol, &cfg));
        }
        if !self.scan.out_of_tree.is_empty() {
            println!("note: loaded on this machine but not part of the kernel, so they need a package built for it: {}", self.scan.out_of_tree.iter().cloned().collect::<Vec<_>>().join(" "));
        }
        let text = std::fs::read_to_string(&file)?;
        Ok((if blind { tune::force(&text, &lto) } else { text }, report))
    }

    fn check(&self, file: &Path) -> Result<(DotConfig, String)> {
        let cfg = DotConfig::load(file)?;
        let version = cfg.version.clone().with_context(|| format!("{} doesn't say which kernel it is for", file.display()))?;
        // The header always has three numbers: 7.4.0 is the release 7.4.
        let version = match version.strip_suffix(".0") {
            Some(v) if v.contains('.') => v.to_string(),
            _ => version.replace(".0-rc", "-rc"),
        };
        let tree = match &self.source {
            Some(s) => s.clone(),
            None => source::tree(&self.cache, &version)?,
        };
        let found = source::version_of(&tree)?;
        if found != version {
            bail!("{} is for Linux {version}, and {} is {found}", file.display(), tree.display());
        }
        let report = check::run(&cfg, &self.scan, &self.set, &self.extra, &Makefiles::read(&tree)?, &Kconfig::read(&tree)?);
        verdict(&report)?;
        Ok((cfg, version))
    }

    fn add(&self, dir: &Path, dry_run: bool) -> Result<()> {
        let (_, version) = self.check(&dir.join("config"))?;
        let (_, sum) = source::tarball(&self.cache, &version)?;
        package::write(dir, &self.set, &version, &sum)?;
        println!("wrote {}", dir.join("package.build").display());
        if dry_run {
            println!("would run: buildbot add {}", dir.display());
            return Ok(());
        }
        let status = Command::new("buildbot").arg("add").arg(dir).status().context("could not start buildbot")?;
        if !status.success() {
            bail!("buildbot add failed ({status})");
        }
        Ok(())
    }
}

/// Print what's missing, and fail if anything is.
fn verdict(r: &check::Report) -> Result<()> {
    if !r.skipped.is_empty() {
        println!("not in this kernel, and not in use: {}", r.skipped.join(" "));
    }
    if !r.dropped.is_empty() {
        println!("off because of `drop`: {}", r.dropped.join(" "));
    }
    for (name, why, what, boot) in &r.missing {
        println!("missing: {name} ({what}) [{}{why}]", if *boot { "needed to boot: " } else { "" });
    }
    for c in &r.gone {
        println!("missing: {} (no Makefile in this kernel builds it: renamed or removed; name its successor in `keep`, then list it in `ignore`) [{}]", c.name, c.why);
    }
    if !r.ok() {
        bail!("{} of {} would not be built", r.missing.len() + r.gone.len(), r.wants.len() + r.gone.len());
    }
    println!("nothing missing: all {} modules and options are there", r.wants.len());
    Ok(())
}

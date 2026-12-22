//! Which modules drive a device: modules.alias patterns against the modalias
//! strings the devices in /sys give.

use std::collections::BTreeSet;
use std::path::Path;

/// Shell-style matching as modprobe does it: `*`, `?`, `[a-z]` and `\x`.
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    // Where to go back to: just after the last `*`, and the text it has eaten.
    let mut back: Option<(usize, usize)> = None;
    while ti < t.len() {
        if p.get(pi) == Some(&b'*') {
            back = Some((pi + 1, ti));
            pi += 1;
            continue;
        }
        match one(&p[pi.min(p.len())..], t[ti]) {
            Some(used) => {
                pi += used;
                ti += 1;
            }
            None => match back {
                Some((bp, bt)) => {
                    pi = bp;
                    ti = bt + 1;
                    back = Some((bp, bt + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|c| *c == b'*')
}

/// Match one byte against the start of a pattern: how much of the pattern it used.
fn one(p: &[u8], c: u8) -> Option<usize> {
    match *p.first()? {
        b'?' => Some(1),
        b'\\' if p.len() > 1 => (p[1] == c).then_some(2),
        b'[' => {
            let end = p.iter().skip(2).position(|x| *x == b']').map(|i| i + 2);
            let Some(end) = end else { return (c == b'[').then_some(1) };
            let (not, set) = match p[1] {
                b'!' | b'^' => (true, &p[2..end]),
                _ => (false, &p[1..end]),
            };
            let mut hit = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == b'-' {
                    hit |= (set[i]..=set[i + 2]).contains(&c);
                    i += 3;
                } else {
                    hit |= set[i] == c;
                    i += 1;
                }
            }
            (hit != not).then_some(end + 1)
        }
        x => (x == c).then_some(1),
    }
}

/// A module's name as the kernel spells it.
pub fn normal(name: &str) -> String {
    name.replace('-', "_")
}

/// Alias patterns with the modules they name.
#[derive(Default)]
pub struct Aliases(Vec<(String, String)>);

impl Aliases {
    /// Add a kernel's modules.alias, and the aliases of what is built into it.
    pub fn add_dir(&mut self, dir: &Path) {
        if let Ok(t) = std::fs::read_to_string(dir.join("modules.alias")) {
            self.add_text(&t);
        }
        if let Ok(b) = std::fs::read(dir.join("modules.builtin.modinfo")) {
            self.add_modinfo(&b);
        }
    }

    pub fn add_text(&mut self, text: &str) {
        for line in text.lines() {
            let mut w = line.split_whitespace();
            if let (Some("alias"), Some(pattern), Some(module)) = (w.next(), w.next(), w.next()) {
                self.0.push((pattern.into(), normal(module)));
            }
        }
    }

    /// NUL-separated `module.key=value` records.
    pub fn add_modinfo(&mut self, bytes: &[u8]) {
        for rec in bytes.split(|b| *b == 0) {
            let rec = String::from_utf8_lossy(rec);
            if let Some((key, value)) = rec.split_once('=')
                && let Some(module) = key.strip_suffix(".alias")
            {
                self.0.push((value.into(), normal(module)));
            }
        }
    }

    pub fn matches(&self, modalias: &str) -> BTreeSet<&str> {
        self.0.iter().filter(|(p, _)| glob(p, modalias)).map(|(_, m)| m.as_str()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob("*", ""));
        assert!(glob("a*c", "abbbc"));
        assert!(glob("a*bc*", "abbcbcx"));
        assert!(!glob("a*c", "abbbd"));
        assert!(glob("a?c", "abc") && !glob("a?c", "ac"));
        assert!(glob("ic0[1-3]", "ic02") && !glob("ic0[1-3]", "ic04"));
        assert!(glob("[!a]b", "cb") && !glob("[!a]b", "ab"));
        assert!(!glob("abc", "abcd") && !glob("abcd", "abc"));
    }

    #[test]
    fn devices_find_their_modules() {
        let mut a = Aliases::default();
        a.add_text(
            "# Aliases extracted from modules themselves.\n\
             alias pci:v*d*sv*sd*bc01sc08i02* nvme\n\
             alias pci:v00008086d00007D55sv*sd*bc03sc*i* xe\n\
             alias pci:v00008086d00007D55sv*sd*bc03sc*i* i915\n\
             alias usb:v*p*d*dc*dsc*dp*ic08isc06ip50in* usb-storage\n\
             alias usb:v0BDAp8153d*dc*dsc*dp*icFFiscFFip00in* r8152\n\
             alias cpu:type:x86,ven*fam*mod*:feature:*0099* aesni_intel\n",
        );
        let found = |m: &str| a.matches(m).into_iter().collect::<Vec<_>>();
        assert_eq!(found("pci:v0000144Dd0000A80Csv0000144Dsd0000A801bc01sc08i02"), ["nvme"]);
        assert_eq!(found("pci:v00008086d00007D55sv00001028sd00000DB9bc03sc00i00"), ["i915", "xe"]);
        assert_eq!(found("usb:v0781p5583d0100dc00dsc00dp00ic08isc06ip50in00"), ["usb_storage"]);
        assert_eq!(found("cpu:type:x86,ven0000fam0006mod009E:feature:,0000,0099,00F0"), ["aesni_intel"]);
        assert!(found("pci:v0000144Dd0000A80Csv0000144Dsd0000A801bc01sc06i01").is_empty());
    }

    #[test]
    fn builtin_aliases_count() {
        let mut a = Aliases::default();
        a.add_modinfo(b"ahci.license=GPL\0ahci.alias=pci:v*d*sv*sd*bc01sc06i01*\0sd-mod.alias=scsi:t-0x00*\0");
        assert_eq!(a.matches("pci:v00008086d0000A353sv0sd0bc01sc06i01").into_iter().collect::<Vec<_>>(), ["ahci"]);
        assert_eq!(a.matches("scsi:t-0x00").into_iter().collect::<Vec<_>>(), ["sd_mod"]);
    }
}

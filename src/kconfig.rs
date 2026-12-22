//! Kconfig files: what each symbol depends on, selects and is selected by.
//! Enough of the language to know what a driver needs; `make olddefconfig`
//! has the last word.

use crate::dotconfig::{DotConfig, Tri};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Const(Tri),
    Sym(String),
    /// Two words and how they compare: = != < > <= >=
    Cmp(String, String, String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
}

const YES: Expr = Expr::Const(Tri::Y);

impl Expr {
    pub fn parse(text: &str) -> Expr {
        let tokens = tokens(text);
        let mut at = 0;
        if tokens.is_empty() { YES } else { or(&tokens, &mut at) }
    }

    fn and(self, other: Expr) -> Expr {
        match (self, other) {
            (YES, e) | (e, YES) => e,
            (a, b) => Expr::And(a.into(), b.into()),
        }
    }

    pub fn eval(&self, cfg: &DotConfig) -> Tri {
        let yes = |b: bool| if b { Tri::Y } else { Tri::N };
        match self {
            Expr::Const(t) => *t,
            Expr::Sym(s) => cfg.tri(s),
            Expr::Not(e) => match e.eval(cfg) {
                Tri::N => Tri::Y,
                Tri::M => Tri::M,
                Tri::Y => Tri::N,
            },
            Expr::And(a, b) => a.eval(cfg).min(b.eval(cfg)),
            Expr::Or(a, b) => a.eval(cfg).max(b.eval(cfg)),
            Expr::Cmp(a, op, b) => {
                let (a, b) = (word(a, cfg), word(b, cfg));
                match (op.as_str(), number(&a), number(&b)) {
                    ("=", ..) => yes(a == b),
                    ("!=", ..) => yes(a != b),
                    ("<", Some(a), Some(b)) => yes(a < b),
                    (">", Some(a), Some(b)) => yes(a > b),
                    ("<=", Some(a), Some(b)) => yes(a <= b),
                    (">=", Some(a), Some(b)) => yes(a >= b),
                    _ => Tri::Y,
                }
            }
        }
    }

    /// True when the expression is only there to say "not built in while X is a
    /// module": `X || !X`, `X || X=n`. It holds whatever X is.
    fn neutral(&self) -> bool {
        let mut alternatives = vec![];
        self.alternatives(&mut alternatives);
        alternatives.iter().any(|a| match a {
            Expr::Sym(s) => alternatives.iter().any(|b| match b {
                Expr::Not(n) => **n == Expr::Sym(s.clone()),
                Expr::Cmp(l, op, r) => l == s && op == "=" && r == "n",
                _ => false,
            }),
            _ => false,
        })
    }

    fn alternatives<'a>(&'a self, out: &mut Vec<&'a Expr>) {
        match self {
            Expr::Or(a, b) => {
                a.alternatives(out);
                b.alternatives(out);
            }
            e => out.push(e),
        }
    }

    /// Every symbol named, except to rule it out.
    pub fn symbols(&self, out: &mut Vec<String>) {
        match self {
            Expr::Const(_) | Expr::Not(_) => {}
            Expr::Sym(s) => out.push(s.clone()),
            Expr::Cmp(l, ..) => out.push(l.clone()),
            Expr::And(a, b) | Expr::Or(a, b) => {
                a.symbols(out);
                b.symbols(out);
            }
        }
    }

    /// The symbols that have to stay on for this to hold, going by `cfg`, where
    /// it does. Of alternatives, one that is built in is enough; otherwise all
    /// that are on are named (keeping too much is harmless).
    pub fn needs(&self, cfg: &DotConfig, out: &mut Vec<String>) {
        match self {
            Expr::Const(_) | Expr::Not(_) => {}
            Expr::Sym(s) => out.push(s.clone()),
            Expr::Cmp(l, op, r) => {
                if op == "=" && matches!(r.as_str(), "y" | "m") || op == "!=" && r == "n" {
                    out.push(l.clone());
                }
            }
            Expr::And(a, b) => {
                a.needs(cfg, out);
                b.needs(cfg, out);
            }
            Expr::Or(..) => {
                if self.neutral() {
                    return;
                }
                let mut all = vec![];
                self.alternatives(&mut all);
                let first = all[0];
                if let Some(fixed) = all.iter().find(|e| e.eval(cfg) == Tri::Y) {
                    return fixed.needs(cfg, out);
                }
                all.retain(|e| e.eval(cfg) != Tri::N);
                if all.is_empty() {
                    all.push(first);
                }
                for e in all {
                    e.needs(cfg, out);
                }
            }
        }
    }
}

impl std::fmt::Display for Expr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Expr::Const(t) => write!(f, "{}", format!("{t:?}").to_lowercase()),
            Expr::Sym(s) => write!(f, "{s}"),
            Expr::Cmp(a, op, b) => write!(f, "{a}{op}{b}"),
            Expr::Not(e) => write!(f, "!{e}"),
            Expr::And(a, b) => write!(f, "{a} && {b}"),
            Expr::Or(a, b) => write!(f, "({a} || {b})"),
        }
    }
}

/// What a word in a comparison stands for: a symbol's value, or itself.
fn word(w: &str, cfg: &DotConfig) -> String {
    if let Some(v) = cfg.raw(w) {
        return v.trim_matches('"').into();
    }
    let symbol = w.starts_with(|c: char| c.is_ascii_uppercase());
    if symbol { "n".into() } else { w.trim_matches('"').into() }
}

fn number(s: &str) -> Option<i64> {
    match s.strip_prefix("0x") {
        Some(h) => i64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

fn tokens(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let start = i;
        match c[i] {
            ' ' | '\t' => {
                i += 1;
                continue;
            }
            '#' => break,
            '$' if c.get(i + 1) == Some(&'(') => {
                // A macro such as $(cc-option,...): one word, up to its own `)`.
                let mut depth = 0;
                while i < c.len() {
                    match c[i] {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 && c[i - 1] == ')' {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                i += 1;
                while i < c.len() && c[i] != c[start] {
                    i += 1;
                }
                i += 1;
            }
            '&' | '|' => i += 2,
            '!' | '<' | '>' if c.get(i + 1) == Some(&'=') => i += 2,
            '(' | ')' | '!' | '=' | '<' | '>' => i += 1,
            _ => {
                while i < c.len() && (c[i].is_alphanumeric() || matches!(c[i], '_' | '-' | '.' | '/')) {
                    i += 1;
                }
                i = i.max(start + 1);
            }
        }
        out.push(c[start..i.min(c.len())].iter().collect());
    }
    out
}

fn or(t: &[String], at: &mut usize) -> Expr {
    let mut e = and(t, at);
    while t.get(*at).is_some_and(|x| x == "||") {
        *at += 1;
        e = Expr::Or(e.into(), and(t, at).into());
    }
    e
}

fn and(t: &[String], at: &mut usize) -> Expr {
    let mut e = term(t, at);
    while t.get(*at).is_some_and(|x| x == "&&") {
        *at += 1;
        e = Expr::And(e.into(), term(t, at).into());
    }
    e
}

fn term(t: &[String], at: &mut usize) -> Expr {
    let Some(first) = t.get(*at) else { return YES };
    *at += 1;
    match first.as_str() {
        "!" => return Expr::Not(term(t, at).into()),
        "(" => {
            let e = or(t, at);
            *at += 1;
            return e;
        }
        _ => {}
    }
    if let Some(op) = t.get(*at).filter(|o| matches!(o.as_str(), "=" | "!=" | "<" | ">" | "<=" | ">=")) {
        let right = t.get(*at + 1).cloned().unwrap_or_default();
        *at += 2;
        return Expr::Cmp(first.clone(), op.clone(), right);
    }
    match first.as_str() {
        "y" => YES,
        "m" => Expr::Const(Tri::M),
        "n" => Expr::Const(Tri::N),
        // What a compiler test answers isn't known here; make will say.
        s if s.starts_with('$') => YES,
        s => Expr::Sym(s.into()),
    }
}

/// One `config` entry. A symbol can have several, in different files.
#[derive(Clone, Debug)]
pub struct Entry {
    pub depends: Expr,
    /// It can be a module.
    pub tristate: bool,
    /// When the symbol can be set by hand.
    pub prompt: Option<Expr>,
    pub selects: Vec<(String, Expr)>,
    /// It has a default of its own.
    pub default: bool,
}

#[derive(Default)]
pub struct Kconfig {
    pub entries: BTreeMap<String, Vec<Entry>>,
    /// Symbol to the ones that select it.
    pub selected_by: BTreeMap<String, Vec<String>>,
}

impl Kconfig {
    pub fn read(src: &Path) -> Result<Kconfig> {
        let mut k = Kconfig::default();
        k.file(src, "Kconfig", &YES)?;
        k.index();
        Ok(k)
    }

    fn index(&mut self) {
        for (name, entries) in &self.entries {
            for (target, _) in entries.iter().flat_map(|e| &e.selects) {
                let by = self.selected_by.entry(target.clone()).or_default();
                if by.last() != Some(name) {
                    by.push(name.clone());
                }
            }
        }
    }

    fn file(&mut self, src: &Path, name: &str, outer: &Expr) -> Result<()> {
        let path = src.join(name);
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        self.text(&text, outer, &mut |k, sub, outer| k.file(src, sub, outer))
    }

    fn text(&mut self, text: &str, outer: &Expr, source: &mut dyn FnMut(&mut Kconfig, &str, &Expr) -> Result<()>) -> Result<()> {
        // The conditions of the menus, ifs and choices around the current line.
        let mut around = vec![outer.clone()];
        // The entry being read, and whether `depends on` belongs to a block instead.
        let mut current: Option<(String, Entry)> = None;
        let mut block = false;
        let mut help: Option<Option<usize>> = None;
        let joined = text.replace("\\\n", " ");
        for raw in joined.lines() {
            let line = raw.trim();
            if let Some(indent) = &mut help {
                if line.is_empty() {
                    continue;
                }
                let here = indentation(raw);
                let first = *indent.get_or_insert(here);
                if here >= first && here > 0 {
                    continue;
                }
                help = None;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (word, rest) = line.split_once([' ', '\t']).unwrap_or((line, ""));
            let rest = rest.trim();
            let starts = matches!(word, "config" | "menuconfig" | "menu" | "endmenu" | "if" | "endif" | "choice" | "endchoice" | "comment" | "source" | "mainmenu");
            if starts {
                self.finish(current.take());
                block = false;
            }
            match word {
                "config" | "menuconfig" => {
                    let depends = around.last().unwrap().clone();
                    current = Some((rest.into(), Entry { depends, tristate: false, prompt: None, selects: vec![], default: false }));
                }
                "menu" | "choice" => {
                    around.push(around.last().unwrap().clone());
                    block = true;
                }
                "if" => around.push(around.last().unwrap().clone().and(Expr::parse(rest))),
                "endmenu" | "endchoice" | "endif" => {
                    if around.len() > 1 {
                        around.pop();
                    }
                }
                "source" => {
                    let sub = rest.trim_matches('"').replace("$(SRCARCH)", "x86");
                    if !sub.contains('$') {
                        source(self, &sub, around.last().unwrap())?;
                    }
                }
                "help" => help = Some(None),
                "depends" => {
                    let (what, when) = condition(rest.trim_start_matches("on").trim());
                    let e = match when {
                        YES => what,
                        when => Expr::Or(Expr::Not(when.into()).into(), what.into()),
                    };
                    if let Some((_, c)) = &mut current {
                        c.depends = c.depends.clone().and(e);
                    } else if block {
                        let top = around.last_mut().unwrap();
                        *top = top.clone().and(e);
                    }
                }
                "bool" | "tristate" | "string" | "int" | "hex" | "prompt" => {
                    if let Some((_, c)) = &mut current {
                        c.tristate |= word == "tristate";
                        if !rest.is_empty() {
                            c.prompt = Some(condition(after_string(rest)).1);
                        }
                    }
                }
                "def_bool" | "def_tristate" | "default" => {
                    if let Some((_, c)) = &mut current {
                        c.default = true;
                        c.tristate |= word == "def_tristate";
                    }
                }
                "select" => {
                    if let Some((_, c)) = &mut current {
                        let (what, when) = condition(rest);
                        if let Expr::Sym(s) = what {
                            c.selects.push((s, when));
                        }
                    }
                }
                _ => {}
            }
        }
        self.finish(current);
        Ok(())
    }

    fn finish(&mut self, entry: Option<(String, Entry)>) {
        if let Some((name, e)) = entry {
            self.entries.entry(name).or_default().push(e);
        }
    }

    pub fn of(&self, sym: &str) -> &[Entry] {
        self.entries.get(sym).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Can the symbol be set by hand, with the values in `cfg`?
    pub fn settable(&self, sym: &str, cfg: &DotConfig) -> bool {
        self.of(sym).iter().any(|e| e.prompt.as_ref().is_some_and(|p| p.eval(cfg) != Tri::N))
    }

    /// Why a symbol is off, in words.
    pub fn why_off(&self, sym: &str, cfg: &DotConfig) -> String {
        let entries = self.of(sym);
        if entries.is_empty() {
            return format!("{sym}: not in this kernel's Kconfig");
        }
        if !self.settable(sym, cfg) {
            let by = self.selected_by.get(sym).map(|v| v.iter().take(4).cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            return format!("{sym}: no prompt, {}", if by.is_empty() { "set by its default".into() } else { format!("selected by {by}") });
        }
        match entries.iter().find(|e| e.depends.eval(cfg) == Tri::N) {
            Some(e) => format!("{sym}: depends on {}", e.depends),
            None => format!("{sym} is off"),
        }
    }
}

fn indentation(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).fold(0, |n, c| if c == '\t' { (n / 8 + 1) * 8 } else { n + 1 })
}

/// Split `X if Y`; without an `if`, Y is always true.
fn condition(text: &str) -> (Expr, Expr) {
    let mut depth = 0;
    let bytes = text.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'i' if depth == 0
                && bytes[i..].starts_with(b"if")
                && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'"')
                && bytes.get(i + 2).is_some_and(|c| c.is_ascii_whitespace() || *c == b'(') =>
            {
                return (Expr::parse(&text[..i]), Expr::parse(&text[i + 2..]));
            }
            _ => {}
        }
    }
    (Expr::parse(text), YES)
}

/// What follows a quoted prompt.
fn after_string(text: &str) -> &str {
    let Some(q) = text.chars().next().filter(|c| matches!(c, '"' | '\'')) else { return text };
    let mut escaped = false;
    for (i, c) in text.char_indices().skip(1) {
        match c {
            '\\' if !escaped => escaped = true,
            c if c == q && !escaped => return &text[i + 1..],
            _ => escaped = false,
        }
    }
    ""
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn from(text: &str) -> Kconfig {
        let mut k = Kconfig::default();
        k.text(text, &YES, &mut |_, _, _| Ok(())).unwrap();
        k.index();
        k
    }

    fn needs(e: &str, cfg: &str) -> Vec<String> {
        let mut out = vec![];
        Expr::parse(e).needs(&DotConfig::parse(cfg), &mut out);
        out
    }

    #[test]
    fn expressions() {
        let c = DotConfig::parse("CONFIG_A=y\nCONFIG_B=m\nCONFIG_V=230105\n");
        let v = |e: &str| Expr::parse(e).eval(&c);
        assert_eq!(v("A && B"), Tri::M);
        assert_eq!(v("A || B"), Tri::Y);
        assert_eq!(v("!B"), Tri::M);
        assert_eq!(v("(A && !X) && B=m"), Tri::Y);
        assert_eq!(v("X || X=n"), Tri::Y);
        assert_eq!(v("V >= 200000 && $(cc-option,-foo(1))"), Tri::Y);
        assert_eq!(v("A && X"), Tri::N);
    }

    #[test]
    fn what_an_expression_needs() {
        let c = "CONFIG_PCI=y\nCONFIG_A=m\nCONFIG_B=m\n";
        assert_eq!(needs("PCI && A", c), ["PCI", "A"]);
        assert_eq!(needs("A || PCI", c), ["PCI"]);
        assert_eq!(needs("A || B || C", c), ["A", "B"]);
        assert!(needs("A || !A", c).is_empty());
        assert!(needs("(A || A=n) && !B", c).is_empty());
        assert_eq!(needs("C || D", c), ["C"]);
    }

    #[test]
    fn entries_know_what_surrounds_them() {
        let k = from(
            "menu \"M\"\n\tdepends on NET\nif WLAN\nconfig IWL\n\ttristate \"Intel\" if EXPERT\n\tdepends on PCI && \\\n\t\tMAC\n\tselect FW if (X || Y)\n\
             \thelp\n\t  config NOT_THIS\n\n\t  depends on NOTHING\nconfig FW\n\ttristate\nendif\nendmenu\nconfig LAST\n\tdef_bool y\n\tdepends on A if B\n",
        );
        let e = &k.of("IWL")[0];
        assert_eq!(e.depends.to_string(), "NET && WLAN && PCI && MAC");
        assert_eq!(e.prompt, Some(Expr::Sym("EXPERT".into())));
        assert_eq!(e.selects[0].0, "FW");
        assert!(k.of("NOT_THIS").is_empty());
        assert!(k.of("FW")[0].prompt.is_none());
        assert_eq!(k.selected_by["FW"], ["IWL"]);
        assert_eq!(k.of("LAST")[0].depends.to_string(), "(!B || A)");
    }
}

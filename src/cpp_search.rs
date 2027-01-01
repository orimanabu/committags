//! C++ receiver names and type relationships are resolved in the selected tree.
mod includes;
mod resolve;
use crate::{
    Search, lines,
    modules::Link,
    parser::Tags,
    scoped_search::{ACTIVE, LAYERS},
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

fn split(name: &str) -> (&str, &str) {
    name.rsplit_once("::").unwrap_or(("", name))
}

type Entries = BTreeMap<(String, bool), Vec<u32>>;

#[derive(Default)]
pub(crate) struct Index {
    compressed: bool,
    includes: BTreeSet<String>,
    offsets: BTreeMap<String, usize>,
    candidates: BTreeMap<(String, String, String), String>,
    postings: BTreeMap<String, Entries>,
    groups: BTreeMap<String, Vec<u8>>,
}

impl Index {
    pub fn new(compressed: bool) -> Self {
        Self {
            compressed,
            ..Self::default()
        }
    }

    // Compressed blocks already share repeated prefixes. Plain postings
    // reference long scope names by byte offset in a per-blob dictionary.
    fn scope(&mut self, name: &str) -> String {
        if self.compressed || name.len() < 6 {
            return name.to_owned();
        }
        let offset = self.offsets.entry(name.to_owned()).or_insert_with(|| {
            let data = self.groups.entry("Cs".into()).or_default();
            let pos = data.len();
            data.extend(name.as_bytes());
            data.push(0);
            pos
        });
        format!("@{offset}")
    }

    fn metadata(&mut self, key: String, fields: &[&str]) {
        let data = self.groups.entry(key).or_default();
        for text in fields {
            data.extend(text.as_bytes());
            data.push(0);
        }
    }

    pub fn declaration(&mut self, full: &str, kind: char) {
        let (owner, name) = split(full);
        if kind == 't' {
            self.metadata(format!("Ct{name}"), &[owner]);
        } else if !owner.is_empty() {
            let owner = self.scope(owner);
            self.metadata(format!("C#{name}"), &[&format!("{kind}{owner}")]);
        }
    }

    pub fn candidate(&mut self, member: &str, scope: &str, receiver: &str, line: usize) {
        let scope = self.scope(scope);
        let rows = self
            .candidates
            .entry((member.into(), scope, receiver.into()))
            .or_default();
        if !rows.is_empty() {
            rows.push(',');
        }
        rows.push_str(&line.to_string());
    }

    pub fn relation(&mut self, kind: char, full: &str, ty: &str) {
        let (owner, name) = split(full);
        let scope = self.scope(owner);
        self.metadata(format!("C{kind}{name}"), &[&scope, ty]);
    }

    pub fn include(&mut self, path: &str) {
        self.includes.insert(path.into());
    }

    pub fn macro_alias(&mut self, name: &str, ty: &str) {
        self.type_edge(name, ty, true);
    }

    pub fn record(&mut self, name: &str, def: bool, line: usize) -> Result<()> {
        if let Some((owner, member)) = name.rsplit_once("::") {
            self.postings
                .entry(owner.to_owned())
                .or_default()
                .entry((member.to_owned(), def))
                .or_default()
                .push(line.try_into()?);
        }
        Ok(())
    }

    // Reverse edges allow Client::send to include Ptr::send and Server.field::send
    // without re-parsing callers after a header edit.
    pub fn edge(&mut self, receiver: &str, ty: &str) {
        self.type_edge(receiver, ty, false);
    }

    fn type_edge(&mut self, receiver: &str, ty: &str, macro_alias: bool) {
        if ty.is_empty() || receiver == ty || ty.contains('\0') || receiver.contains('\0') {
            return;
        }
        // Verify global aliases in the active snapshot before following them.
        if !receiver.contains('.') {
            let names = self.groups.entry(format!("C={receiver}")).or_default();
            if macro_alias {
                names.push(b'#');
            }
            names.extend(ty.as_bytes());
            names.push(0);
        }
        let (ns, short) = split(ty);
        let receiver = if let Some((owner, member)) = receiver.split_once('.') {
            format!("{}.{}", self.scope(owner), member)
        } else {
            receiver.to_owned()
        };
        let buf = self.groups.entry(format!("C+{short}")).or_default();
        // Preserve an explicit global qualifier even for a single type name.
        if ty.starts_with("::") && ns.is_empty() {
            buf.extend(b"::");
        }
        buf.extend(ns.as_bytes());
        buf.push(0);
        buf.extend(receiver.as_bytes());
        buf.push(0);
    }

    // Group simple names by their leading byte. Keep tiny blobs on the
    // existing path, where a separate directory would cost more than it saves.
    pub fn simple(&mut self, local: Tags, tags: &mut Tags) {
        if local.len() < 16 {
            tags.extend(local);
            return;
        }
        let mut last = String::new();
        for ((name, def, _), mut rows) in local {
            let buf = self.groups.entry(simple_key(&name)).or_default();
            encode(buf, &last, &name, def, &mut rows);
            last = name;
        }
    }

    pub fn store(mut self, id: i64, links: &mut Vec<Link>) {
        // Include order is irrelevant for the direct alias visibility check.
        // Adjacent sorted paths frequently share long directory prefixes.
        if !self.includes.is_empty() {
            let buf = self.groups.entry("Ci".into()).or_default();
            let mut last = String::new();
            for path in std::mem::take(&mut self.includes) {
                let prefix = last
                    .bytes()
                    .zip(path.bytes())
                    .take(255)
                    .take_while(|(a, b)| a == b)
                    .count();
                buf.push(prefix as u8);
                buf.extend(&path.as_bytes()[prefix..]);
                buf.push(0);
                last = path;
            }
        }
        for ((member, scope, receiver), rows) in std::mem::take(&mut self.candidates) {
            self.metadata(format!("C?{member}"), &[&scope, &receiver, &rows]);
        }
        for (owner, entries) in self.postings {
            let (ns, short) = split(&owner);
            let buf = self.groups.entry(format!("C:{short}")).or_default();
            buf.extend(ns.as_bytes());
            buf.push(0);
            let mut last = String::new();
            for ((member, def), mut rows) in entries {
                encode(buf, &last, &member, def, &mut rows);
                last = member;
            }
            buf.push(0);
        }
        for (key, data) in self.groups {
            links.push(Link::Deferred {
                blob: id,
                key,
                data,
            });
        }
    }
}

fn simple_key(name: &str) -> String {
    format!("C!{}", name.as_bytes()[0])
}

// The control byte holds the definition bit and one plus the common byte
// prefix length. Zero terminates a group. Positive LEB128 gaps contain no NUL.
fn encode(buf: &mut Vec<u8>, last: &str, name: &str, def: bool, rows: &mut [u32]) {
    let prefix = last
        .bytes()
        .zip(name.bytes())
        .take(126)
        .take_while(|(a, b)| a == b)
        .count();
    buf.push((prefix as u8 + 1) | if def { 128 } else { 0 });
    buf.extend(&name.as_bytes()[prefix..]);
    buf.push(0);
    lines::encode_gaps(rows, buf);
    buf.push(0);
}

fn field<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
    let i = bytes
        .iter()
        .position(|b| *b == 0)
        .context("truncated C++ record")?;
    let value = &bytes[..i];
    *bytes = &bytes[i + 1..];
    Ok(value)
}

const INTERNAL: char = crate::type_resolution::INTERNAL;

// Only C++ type edges contain NUL-delimited UTF-8 fields. Replace the
// delimiters with an impossible UTF-8 byte inside the posting block.
pub(crate) fn compress(
    links: &mut Vec<Link>,
    blocks: &mut Vec<crate::blocks::Block>,
    base: i64,
    opt: crate::blocks::Options,
) -> Result<()> {
    let mut edges = BTreeMap::new();
    let is_edge = |link: &mut Link| match link {
        Link::Deferred { key, .. } => key.starts_with('C') && key != "Ci",
        _ => false,
    };
    for link in links.extract_if(.., is_edge) {
        if let Link::Deferred { blob, key, data } = link {
            edges.insert((format!("{INTERNAL}{key}"), false, blob), data);
        }
    }
    if !edges.is_empty() {
        blocks.extend(crate::blocks::encode_records(
            edges,
            base,
            opt,
            |data, raw| {
                raw.extend(data.into_iter().map(|b| if b == 0 { 255 } else { b }));
            },
        )?);
    }
    Ok(())
}

fn compressed_records(
    search: &Search,
    keys: &[String],
    mut read: impl FnMut(&str, i64, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut active = search.db.prepare_cached(&format!(
        "{LAYERS}, t(blob) AS (VALUES(?2))
             SELECT EXISTS(SELECT 1 FROM layers CROSS JOIN t CROSS JOIN files f WHERE 1 {ACTIVE})"
    ))?;
    let mut buf = Vec::new();
    crate::blocks::lookup_many(search.db, keys, |symbol, blob, _, data| {
        if active.query_row(params![search.id, blob], |r| r.get::<_, bool>(0))? {
            buf.clear();
            buf.extend(data.iter().map(|&b| if b == 255 { 0 } else { b }));
            read(&symbol[INTERNAL.len_utf8()..], blob, &buf)?;
        }
        Ok(())
    })
}

fn records(
    search: &Search,
    key: &str,
    mut read: impl FnMut(i64, &[u8]) -> Result<()>,
) -> Result<()> {
    if search.compressed {
        return compressed_records(search, &[format!("{INTERNAL}{key}")], |_, blob, data| {
            read(blob, data)
        });
    }
    let mut stmt = search.db.prepare_cached(&format!(
        "{LAYERS} SELECT t.blob,t.data FROM deferred t WHERE t.symbol=?2
          AND EXISTS(SELECT 1 FROM layers CROSS JOIN files f WHERE 1 {ACTIVE})"
    ))?;
    let mut rows = stmt.query(params![search.id, key])?;
    while let Some(row) = rows.next()? {
        read(row.get(0)?, row.get_ref(1)?.as_blob()?)?;
    }
    Ok(())
}

fn postings(
    search: &Search,
    owner: Option<&str>,
    member: &str,
    def: bool,
    alias: bool,
) -> Result<()> {
    let key = owner.map_or_else(|| simple_key(member), |s| format!("C:{}", split(s).1));
    let namespace = owner.and_then(|s| s.rsplit_once("::")).map(|(ns, _)| ns);
    let mut insert = search
        .db
        .prepare_cached("INSERT INTO matches VALUES(?,?,?)")?;
    let mut name = Vec::<u8>::new();
    records(search, &key, |id, mut data| {
        while !data.is_empty() {
            let ns = if owner.is_some() {
                field(&mut data)?
            } else {
                &[]
            };
            let matched = namespace.is_none_or(|want| want.as_bytes() == ns);
            name.clear();
            while !data.is_empty() {
                let key = field(&mut data)?;
                if key.is_empty() {
                    break;
                }
                let rows = field(&mut data)?;
                if !matched {
                    continue;
                }
                let prefix = usize::from(key[0] & 127);
                ensure!(
                    prefix > 0 && prefix <= name.len() + 1,
                    "invalid C++ name prefix"
                );
                name.truncate(prefix - 1);
                name.extend(&key[1..]);
                let definition = key[0] & 128 != 0;
                if name == member.as_bytes() && (!def || definition) && !(alias && definition) {
                    insert.execute(params![id, rows, definition])?;
                }
            }
        }
        Ok(())
    })
}

pub(super) fn lookup(search: &Search, name: &str, def: bool) -> Result<()> {
    let Some((owner, member)) = name.rsplit_once("::") else {
        if !search.compressed && !name.is_empty() {
            postings(search, None, name, def, false)?;
        }
        return Ok(());
    };
    if !search.compressed {
        postings(search, Some(owner), member, def, false)?;
    }
    Ok(())
}

pub(super) fn references(search: &Search, name: &str) -> Result<crate::Hits> {
    let Some((owner, member)) = name.rsplit_once("::") else {
        return Ok(vec![]);
    };
    let mut resolver = resolve::Resolver::default();
    let mut field_calls = Vec::new();
    let Some(mut hits) = resolve::calls(search, owner, member, &mut field_calls, &mut resolver)?
    else {
        return Ok(vec![]);
    };
    let mut seen = BTreeSet::from([owner.to_owned()]);
    let mut pending = vec![owner.to_owned()];
    let mut fields = BTreeSet::new();

    let mut skipped = 0;
    let mut graph = includes::Graph::default();
    let mut followed = 0;
    while let Some(ty) = pending.pop() {
        let (ns, short) = split(&ty);
        let mut candidates = BTreeSet::new();
        records(search, &format!("C+{short}"), |blob, mut data| {
            let mut cache = None;
            while !data.is_empty() {
                let target = field(&mut data)?;
                let receiver = std::str::from_utf8(field(&mut data)?)?;
                if let Some((scope, member)) = receiver.split_once('.') {
                    if field_calls.is_empty() {
                        continue;
                    }
                    let scope = resolve::expand(search, blob, &mut cache, scope)?;
                    if !ns.is_empty() {
                        let spelling = match std::str::from_utf8(target)? {
                            "" => short.to_owned(),
                            "::" => format!("::{short}"),
                            prefix => format!("{prefix}::{short}"),
                        };
                        let resolved = resolver.target(search, scope, &spelling)?;
                        if resolved
                            .as_deref()
                            .unwrap_or(spelling.trim_start_matches("::"))
                            != ty
                        {
                            continue;
                        }
                    }
                    candidates.insert(format!("{scope}.{member}"));
                } else if ns.is_empty() || ns.as_bytes() == target {
                    candidates.insert(receiver.to_owned());
                }
            }
            Ok(())
        })?;
        for receiver in candidates {
            if !seen.insert(receiver.clone()) {
                continue;
            }
            if !receiver.contains('.') {
                // Bound transitive aliases independently of the number of fields.
                if followed >= 256 {
                    skipped += 1;
                    continue;
                }
                followed += 1;
                let targets = resolve::Targets::load(search, &receiver)?;
                if targets.unique() {
                    pending.push(receiver.clone());
                }
                targets.append(search, &receiver, member, &ty, &mut hits, &mut graph)?;
            } else {
                fields.insert(receiver);
            }
        }
    }
    if search.cpp_diagnostics {
        eprintln!(
            "cpp_candidate_sites={} cpp_include_cutoffs={} cpp_alias_skipped={skipped} cpp_base_cutoffs={} cpp_base_cycles={}",
            resolver.candidate_lines, graph.cutoffs, resolver.base_cutoffs, resolver.base_cycles
        );
    }
    for (blob, receiver, rows) in field_calls {
        // Raw pointers use the ordinary field key. Smart pointers only
        // match the marked arrow form, never calls such as ptr.reset().
        if fields.contains(&receiver)
            || receiver
                .split_once(".>")
                .is_some_and(|(owner, name)| fields.contains(&format!("{owner}.{name}")))
        {
            resolve::append_rows(search, blob, &rows, &mut hits)?;
        }
    }
    Ok(hits)
}

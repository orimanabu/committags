//! Collect Python names and deferred module links without importing project code.
use crate::type_resolution::{
    INTERNAL, MAX_STEPS, MAX_UNION, UNION, chain_site, split_arguments, union_args,
};
use crate::{modules::Link, parser::Tags};
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

pub(super) struct Extractor(Parser);
impl Extractor {
    pub(super) fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_python::LANGUAGE.into())?;
        Ok(Self(parser))
    }

    pub(super) fn collect(
        &mut self,
        bytes: &[u8],
        blob: i64,
        tags: &mut Tags,
        links: &mut Vec<Link>,
    ) -> Result<()> {
        let tree = self
            .0
            .parse(bytes, None)
            .context("Python parse cancelled")?;
        let mut v = Visitor {
            bytes,
            blob,
            tags,
            links,
            bindings: vec![HashMap::new()],
            class: None,
            functions: 0,
            sites: HashMap::new(),
        };
        v.walk(tree.root_node(), 0);
        for ((symbol, def, source), lines) in v.sites {
            links.push(Link::ScopeSite {
                intern: false,
                blob,
                symbol,
                def,
                source,
                lines,
            });
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Form<'a> {
    Direct,
    Sequence,
    Iterable,
    Mapping,
    Awaitable,
    // Keep the producer in the caller blob. Only a matching declaration in
    // the selected revision can turn its result into a concrete type.
    Call(Vec<&'a str>),
}

#[derive(Clone, PartialEq, Eq)]
struct Target<'a> {
    form: Form<'a>,
    args: String,
    source: String,
    name: &'a str,
}
impl<'a> Target<'a> {
    fn local(name: &'a str) -> Self {
        Self {
            form: Form::Direct,
            args: String::new(),
            source: String::new(),
            name,
        }
    }
    fn ty(&self) -> String {
        if self.args.starts_with('@') {
            self.args.clone()
        } else if self.source.is_empty() {
            format!("{}{}", self.name, self.args)
        } else {
            format!("{}|{}{}", self.name, self.source, self.args)
        }
    }
    fn step(mut self, op: &'a str) -> Option<Self> {
        match &mut self.form {
            Form::Direct => self.form = Form::Call(vec![op]),
            Form::Call(steps) if steps.len() < MAX_STEPS => steps.push(op),
            _ => return None,
        }
        Some(self)
    }
    fn module(&self) -> String {
        if self.name.is_empty() {
            return self.source.clone();
        }
        if self.source.ends_with('.') {
            format!("{}{}", self.source, self.name)
        } else {
            format!("{}.{}", self.source, self.name)
        }
    }
}

struct Class<'a> {
    params: Vec<&'a str>,
    name: &'a str,
    base: Option<Target<'a>>,
    fields: HashMap<&'a str, Target<'a>>,
    level: usize,
}

struct Visitor<'a, 'b> {
    bytes: &'a [u8],
    blob: i64,
    tags: &'b mut Tags,
    links: &'b mut Vec<Link>,
    bindings: Vec<HashMap<&'a str, Option<Target<'a>>>>,
    class: Option<Class<'a>>,
    functions: usize,
    sites: HashMap<(String, bool, String), Vec<u32>>,
}

impl<'a> Visitor<'a, '_> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.bytes[n.byte_range()]).unwrap_or("")
    }
    fn tag(&mut self, n: Node, def: bool) {
        let name = self.text(n);
        if !name.is_empty() {
            self.tags
                .entry((name.into(), def, self.blob))
                .or_default()
                .push(n.start_position().row as u32 + 1);
        }
    }
    fn site(&mut self, n: Node, symbol: String, def: bool, source: String) {
        self.sites
            .entry((symbol, def, source))
            .or_default()
            .push(n.start_position().row as u32 + 1);
    }
    fn edge(&mut self, name: &str, t: &Target, inherits: bool) {
        self.links.push(Link::ScopeEdge {
            blob: self.blob,
            name: name.into(),
            target: t.name.into(),
            source: t.source.clone(),
            inherits,
        });
    }
    fn bind(&mut self, name: &'a str, target: Option<Target<'a>>) {
        self.bindings.last_mut().unwrap().insert(name, target);
    }
    fn binding(&self, name: &str) -> Option<Target<'a>> {
        self.bindings
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))?
            .clone()
    }
    fn imports(&mut self, n: Node) {
        let module = n.child_by_field_name("module_name").map(|m| self.text(m));
        let public = self.functions == 0 && self.class.is_none();
        if let Some(source) = module
            && public
            && n.named_children(&mut n.walk())
                .any(|c| c.kind() == "wildcard_import")
        {
            self.edge(
                "*",
                &Target {
                    form: Form::Direct,
                    args: String::new(),
                    source: source.into(),
                    name: "*",
                },
                false,
            );
        }
        for item in n.children_by_field_name("name", &mut n.walk()) {
            let name = self.text(item.child_by_field_name("name").unwrap_or(item));
            let alias = item.child_by_field_name("alias").map(|a| self.text(a));
            let (local, t) = if let Some(source) = module {
                (
                    alias.unwrap_or(name),
                    Target {
                        form: Form::Direct,
                        args: String::new(),
                        source: source.into(),
                        name,
                    },
                )
            } else {
                let root = name.split('.').next().unwrap_or(name);
                (
                    alias.unwrap_or(root),
                    Target {
                        form: Form::Direct,
                        args: String::new(),
                        source: if alias.is_some() { name } else { root }.into(),
                        name: "",
                    },
                )
            };
            if public && module.is_some() {
                self.edge(local, &t, false);
            }
            self.bind(local, Some(t));
        }
    }

    fn union_annotation(&self, parts: Vec<&'a str>, depth: usize) -> Option<Target<'a>> {
        if parts.len() > MAX_UNION {
            return None;
        }
        let mut members = parts
            .into_iter()
            .map(str::trim)
            .filter(|part| *part != "None")
            .map(|part| self.annotation(part, depth + 1));
        let first = members.next()??;
        let mut types = Vec::new();
        for other in members {
            let other = other?;
            // Python stores the container separately from its element type.
            // Do not project an operation onto incompatible containers.
            if other.form != first.form {
                return None;
            }
            types.push(other.ty());
        }
        if types.is_empty() {
            return Some(first);
        }
        types.push(first.ty());
        let mut result = Target::local(UNION);
        result.args = union_args(types)?;
        result.form = first.form;
        Some(result)
    }

    // Accept only known names in annotations, including quoted forward
    // references. Never interpret arbitrary strings elsewhere in the program.
    fn annotation(&self, text: &'a str, depth: usize) -> Option<Target<'a>> {
        if depth > 32 {
            return None;
        }
        let text = text.trim();
        for (start, end) in [('"', '"'), ('\'', '\''), ('(', ')')] {
            if let Some(inner) = text.strip_prefix(start).and_then(|t| t.strip_suffix(end)) {
                return self.annotation(inner, depth + 1);
            }
        }
        // A union nested inside a generic argument does not split the outer type.
        let mut parts = Vec::new();
        let mut start = 0;
        let mut brackets = 0usize;
        for (offset, ch) in text.char_indices() {
            match ch {
                '[' | '(' => brackets += 1,
                ']' | ')' => brackets = brackets.checked_sub(1)?,
                '|' if brackets == 0 => {
                    parts.push(&text[start..offset]);
                    if parts.len() >= MAX_UNION {
                        return None;
                    }
                    start = offset + 1;
                }
                _ => {}
            }
        }
        if brackets != 0 {
            return None;
        }
        if start != 0 {
            parts.push(&text[start..]);
            return self.union_annotation(parts, depth);
        }
        if matches!(text, "Self" | "typing.Self" | "typing_extensions.Self") {
            return Some(Target::local(self.class.as_ref()?.name));
        }
        if let Some(i) = self
            .class
            .as_ref()
            .and_then(|c| c.params.iter().position(|p| *p == text))
        {
            let mut slot = Target::local(text);
            slot.args = format!("@{i}");
            return Some(slot);
        }
        let mut type_args = String::new();
        let mut name = text;
        if let Some((head, args)) = text.strip_suffix(']').and_then(|t| t.split_once('[')) {
            name = head.trim();
            let alias = self.binding(name);
            let wrapper = alias
                .as_ref()
                .filter(|t| matches!(t.source.as_str(), "typing" | "typing_extensions"))
                .map_or_else(|| name.rsplit('.').next().unwrap_or(name), |t| t.name);
            match wrapper {
                "Optional" => return self.annotation(args, depth + 1),
                "Union" => {
                    return self
                        .union_annotation(split_arguments(args.trim_end_matches(',')), depth);
                }
                "list" | "List" | "Sequence" | "MutableSequence" | "tuple" | "Tuple"
                | "Iterable" | "Iterator" | "set" | "Set" | "dict" | "Dict" | "Mapping"
                | "MutableMapping" | "Awaitable" => {
                    let (form, element) = match wrapper {
                        "dict" | "Dict" | "Mapping" | "MutableMapping" => {
                            (Form::Mapping, args.split_once(',')?.1)
                        }
                        "tuple" | "Tuple" => {
                            let (item, ellipsis) = args.rsplit_once(',')?;
                            if ellipsis.trim() != "..." {
                                return None;
                            }
                            (Form::Sequence, item)
                        }
                        "Iterable" | "Iterator" | "set" | "Set" => (Form::Iterable, args),
                        "Awaitable" => (Form::Awaitable, args),
                        _ => (Form::Sequence, args),
                    };
                    let mut item = self.annotation(element, depth + 1)?;
                    if item.form != Form::Direct {
                        return None;
                    }
                    item.form = form;
                    return Some(item);
                }
                _ => {
                    let values = split_arguments(args)
                        .into_iter()
                        .map(|arg| {
                            self.annotation(arg, depth + 1)
                                .filter(|t| t.form == Form::Direct)
                                .map_or_else(|| "?".into(), |t| t.ty())
                        })
                        .collect::<Vec<_>>();
                    type_args = format!("<{}>", values.join(","));
                }
            }
        }
        let mut path = name.split('.');
        let mut target = self.binding(path.next()?.trim())?;
        for segment in path {
            let segment = segment.trim();
            if target.source.is_empty()
                || segment.is_empty()
                || !segment.chars().all(|c| c == '_' || c.is_alphanumeric())
            {
                return None;
            }
            target = Target {
                form: Form::Direct,
                args: String::new(),
                source: target.module(),
                name: segment,
            };
        }
        if !type_args.is_empty() {
            target.args = type_args;
        }
        Some(target)
    }

    fn bind_pattern(&mut self, n: Node, ty: Option<Target<'a>>, depth: usize) {
        if depth > 160 {
            return;
        }
        match n.kind() {
            "identifier" => {
                self.tag(n, true);
                self.bind(self.text(n), ty);
            }
            "as_pattern_target" | "parenthesized_expression" => {
                if let Some(child) = n.named_child(0) {
                    self.bind_pattern(child, ty, depth + 1);
                }
            }
            "tuple" | "list" | "tuple_pattern" | "list_pattern" | "pattern_list"
            | "list_splat_pattern" | "list_splat" => {
                for child in n.named_children(&mut n.walk()) {
                    self.bind_pattern(child, None, depth + 1);
                }
            }
            _ => self.walk(n, depth + 1),
        }
    }

    fn loop_element(&self, iterable: Node) -> Option<Target<'a>> {
        if !matches!(iterable.kind(), "list" | "tuple" | "set") {
            let values = iterable.kind() == "call"
                && iterable
                    .child_by_field_name("function")
                    .and_then(|f| f.child_by_field_name("attribute"))
                    .is_some_and(|a| self.text(a) == "values");
            let expr = if values {
                iterable
                    .child_by_field_name("function")?
                    .child_by_field_name("object")?
            } else {
                iterable
            };
            let mut t = self.infer(expr, 0)?;
            if matches!(t.form, Form::Call(_)) {
                return t.step(if values { "%values" } else { "%element" });
            }
            if !matches!(
                (values, t.form),
                (false, Form::Sequence | Form::Iterable) | (true, Form::Mapping)
            ) {
                return None;
            }
            t.form = Form::Direct;
            return Some(t);
        }
        let mut cursor = iterable.walk();
        let mut items = iterable
            .named_children(&mut cursor)
            .filter(|n| n.kind() != "comment");
        let first = self.infer(items.next()?, 0)?;
        items
            .all(|n| self.infer(n, 0).as_ref() == Some(&first))
            .then_some(first)
    }

    // Visit each statement once. Collect class attributes and constructor
    // assignments before analyzing methods that may appear earlier in the file.
    fn class_body(&mut self, body: Node, depth: usize) {
        let mut methods = Vec::new();
        let mut initializers = Vec::new();
        for child in body.named_children(&mut body.walk()) {
            let decl = child.child_by_field_name("definition").unwrap_or(child);
            if decl.kind() != "function_definition" {
                self.walk(child, depth + 1);
            } else if decl
                .child_by_field_name("name")
                .is_some_and(|n| self.text(n) == "__init__")
            {
                initializers.push(child);
            } else {
                methods.push(child);
            }
        }
        for init in initializers {
            self.walk(init, depth + 1);
        }
        let fields = self.class.as_ref().unwrap().fields.clone();
        for method in methods {
            self.walk(method, depth + 1);
            self.class.as_mut().unwrap().fields.clone_from(&fields);
        }
    }

    fn infer(&self, n: Node, depth: usize) -> Option<Target<'a>> {
        if depth > 32 {
            return None;
        }
        match n.kind() {
            "identifier" => self.binding(self.text(n)),
            "type" => self.annotation(self.text(n), 0),
            "await" => {
                let mut t = self.infer(n.named_child(0)?, depth + 1)?;
                t.form = match t.form {
                    Form::Awaitable => Form::Direct,
                    Form::Call(_) => return t.step("%await"),
                    _ => return None,
                };
                Some(t)
            }
            "subscript" => {
                let mut t = self.infer(n.child_by_field_name("value")?, depth + 1)?;
                match t.form {
                    Form::Call(_) if n.child_by_field_name("subscript")?.kind() != "slice" => {
                        return t.step("%index");
                    }
                    Form::Sequence | Form::Mapping => {
                        if n.child_by_field_name("subscript")?.kind() != "slice" {
                            t.form = Form::Direct;
                        }
                    }
                    Form::Direct if t.name.starts_with(char::is_uppercase) => {
                        return self.annotation(self.text(n), depth + 1).or(Some(t));
                    }
                    _ => return None,
                }
                Some(t)
            }
            "generic_type" | "parenthesized_expression" => self.infer(n.named_child(0)?, depth + 1),
            "attribute" => {
                let object = n.child_by_field_name("object")?;
                let name = self.text(n.child_by_field_name("attribute")?);
                if matches!(self.text(object), "self" | "cls") {
                    return self.class.as_ref()?.fields.get(name).cloned();
                }
                let t = self.infer(object, depth + 1)?;
                if t.source.is_empty() || t.form != Form::Direct {
                    return None;
                }
                Some(Target {
                    form: Form::Direct,
                    args: String::new(),
                    source: t.module(),
                    name,
                })
            }
            "call" => {
                let f = n.child_by_field_name("function")?;
                if self.text(f) == "super" {
                    return self.class.as_ref()?.base.clone();
                }
                let (mut t, method) = self.callee(f, depth + 1)?;
                if method == "get" {
                    let list = n.child_by_field_name("arguments")?;
                    let mut cursor = list.walk();
                    let mut args = list.named_children(&mut cursor).filter(|a| !a.is_extra());
                    let key = args.next();
                    // A different default can change the result type. Preserve
                    // ordinary get calls for custom methods and ORM lookups.
                    let known = key.is_some_and(|key| {
                        !matches!(
                            key.kind(),
                            "keyword_argument" | "list_splat" | "dictionary_splat"
                        )
                    }) && args.next().is_none_or(|a| a.kind() == "none")
                        && args.next().is_none();
                    if t.form == Form::Mapping {
                        t.form = Form::Direct;
                        return known.then_some(t);
                    }
                    if known && matches!(t.form, Form::Call(_)) {
                        return t.step("%get");
                    }
                }
                if method.is_empty()
                    && t.name == "cast"
                    && matches!(t.source.as_str(), "typing" | "typing_extensions")
                {
                    let list = n.child_by_field_name("arguments")?;
                    let mut cursor = list.walk();
                    let mut args = list.named_children(&mut cursor).filter(|a| !a.is_extra());
                    let ty = args.next()?;
                    let value = args.next()?;
                    if args.next().is_some()
                        || matches!(
                            value.kind(),
                            "keyword_argument" | "list_splat" | "dictionary_splat"
                        )
                    {
                        return None;
                    }
                    return self.annotation(self.text(ty), depth + 1);
                }
                if !method.is_empty() {
                    return t.step(method);
                }
                if !t.name.starts_with(char::is_uppercase) {
                    return t.step("%call");
                }
                Some(t)
            }
            _ => None,
        }
    }

    // Resolve either a free function/constructor or a method on a known owner.
    fn callee(&self, f: Node, depth: usize) -> Option<(Target<'a>, &'a str)> {
        if f.kind() == "attribute" {
            let object = f.child_by_field_name("object")?;
            let member = self.text(f.child_by_field_name("attribute")?);
            // A class-valued field such as self.model can itself be a constructor.
            if matches!(self.text(object), "self" | "cls")
                && let Some(field) = self.class.as_ref().and_then(|c| c.fields.get(member))
                && field.form == Form::Direct
                && field.name.starts_with(char::is_uppercase)
            {
                return Some((field.clone(), ""));
            }
            let t = self.infer(object, depth + 1)?;
            if matches!(t.form, Form::Call(_)) || (t.form == Form::Mapping && member == "get") {
                return Some((t, member));
            }
            if t.form != Form::Direct {
                return None;
            }
            if t.name.is_empty() || (!t.source.is_empty() && t.name.starts_with(char::is_lowercase))
            {
                return Some((
                    Target {
                        form: Form::Direct,
                        args: String::new(),
                        source: t.module(),
                        name: member,
                    },
                    "",
                ));
            }
            return Some((t, member));
        }
        let t = self.infer(f, depth + 1)?;
        (t.form == Form::Direct && !t.name.is_empty()).then_some((t, ""))
    }

    fn call(&mut self, f: Node) {
        if let Some(attr) = f.child_by_field_name("attribute")
            && let Some(t) = f
                .child_by_field_name("object")
                .and_then(|o| self.infer(o, 0))
        {
            let steps: &[&str] = match &t.form {
                Form::Call(steps) => steps,
                Form::Direct if t.name == UNION => &[],
                _ => return self.direct_call(f),
            };
            let (key, recipe) = chain_site(self.text(attr), &t.ty(), steps);
            self.site(attr, key, false, recipe);
            return;
        }
        self.direct_call(f);
    }

    fn direct_call(&mut self, f: Node) {
        if let Some((t, member)) = self.callee(f, 0)
            && t.form == Form::Direct
        {
            let key = if member.is_empty() {
                t.name.to_owned()
            } else {
                format!("{}.{member}", t.name)
            };
            self.site(
                f.child_by_field_name("attribute").unwrap_or(f),
                key,
                false,
                t.source,
            );
        }
    }

    fn signature(&mut self, n: Node, owner: Option<&'a str>, name: &str) {
        let mut awaited = n.children(&mut n.walk()).any(|c| c.kind() == "async");
        let ty = if let Some(ret) = n.child_by_field_name("return_type") {
            self.annotation(self.text(ret), 0)
        } else {
            owner
                .filter(|_| returns_self(n, self.bytes))
                .map(Target::local)
        };
        let Some(t) = ty else {
            return;
        };
        if t.name.is_empty() {
            return;
        }
        let mut ty = t.ty();
        if owner.is_some()
            && t.form == Form::Direct
            && !awaited
            && n.child_by_field_name("return_type").is_none_or(|r| {
                matches!(
                    self.text(r),
                    "Self" | "typing.Self" | "typing_extensions.Self"
                )
            })
        {
            ty = "%this".into();
        }
        match t.form {
            Form::Direct => {}
            Form::Awaitable if !awaited => awaited = true,
            Form::Sequence => ty = format!("%Sequence<{ty}>"),
            Form::Mapping => ty = format!("%Mapping<{ty}>"),
            Form::Iterable => ty = format!("%Iterable<{ty}>"),
            _ => return,
        }
        if awaited {
            ty = format!("%Promise<{ty}>");
        }
        let symbol = owner.map_or_else(|| name.to_owned(), |c| format!("{c}.{name}"));
        self.site(n, format!("{INTERNAL}R{symbol}"), true, ty);
    }

    fn walk(&mut self, n: Node, depth: usize) {
        if depth > 160 {
            return;
        }
        let field = |key| n.child_by_field_name(key);
        match n.kind() {
            "module" => {
                // Functions can use global names declared later in the module.
                for child in n.named_children(&mut n.walk()) {
                    let decl = child.child_by_field_name("definition").unwrap_or(child);
                    if matches!(decl.kind(), "class_definition" | "function_definition")
                        && let Some(id) = decl.child_by_field_name("name")
                    {
                        let name = self.text(id);
                        self.bind(name, Some(Target::local(name)));
                    }
                }
            }
            "import_statement" | "import_from_statement" => {
                self.imports(n);
                return;
            }
            "class_definition" => {
                let Some(id) = field("name") else { return };
                let name = self.text(id);
                self.tag(id, true);
                self.site(id, name.into(), true, String::new());
                let generic = |text: &'a str| {
                    let (head, _) = text.split_once('[')?;
                    matches!(
                        head,
                        "Generic" | "typing.Generic" | "typing_extensions.Generic"
                    )
                    .then_some(&text[head.len()..])
                };
                let params = field("type_parameters")
                    .map(|p| self.text(p))
                    .or_else(|| {
                        let bases = field("superclasses")?;
                        bases
                            .named_children(&mut bases.walk())
                            .find_map(|n| generic(self.text(n)))
                    })
                    .and_then(|p| p.strip_prefix('[')?.strip_suffix(']'))
                    .map(|args| split_arguments(args).into_iter().map(str::trim).collect())
                    .unwrap_or_default();
                // Resolve parent arguments in the child's type parameter scope.
                let old = self.class.replace(Class {
                    params,
                    name,
                    base: None,
                    fields: HashMap::new(),
                    level: self.functions,
                });
                if let Some(bases) = field("superclasses") {
                    for b in bases.named_children(&mut bases.walk()) {
                        if generic(self.text(b)).is_some() {
                            continue;
                        }
                        if let Some(t) = self.infer(b, 0)
                            && t.form == Form::Direct
                            && !t.name.is_empty()
                        {
                            if !t.args.is_empty() {
                                self.site(id, format!("{INTERNAL}P{name}"), true, t.ty());
                            }
                            self.edge(name, &t, true);
                            self.class.as_mut().unwrap().base.get_or_insert(t);
                        }
                    }
                    self.walk(bases, depth + 1);
                }
                self.bind(name, Some(Target::local(name)));
                self.bindings.push(HashMap::new());
                if let Some(body) = field("body") {
                    self.class_body(body, depth + 1);
                }
                self.bindings.pop();
                self.class = old;
                return;
            }
            "function_definition" | "lambda" => {
                let owner = self
                    .class
                    .as_ref()
                    .filter(|c| c.level == self.functions)
                    .map(|c| c.name);
                if let Some(id) = field("name") {
                    let name = self.text(id);
                    self.tag(id, true);
                    if owner.is_some() || self.functions == 0 {
                        self.signature(n, owner, name);
                    }
                    if let Some(class) = owner {
                        self.site(id, format!("{class}.{name}"), true, String::new());
                    } else if self.functions == 0 {
                        self.site(id, name.into(), true, String::new());
                    }
                    self.bind(name, Some(Target::local(name)));
                }
                self.bindings.push(HashMap::new());
                self.functions += 1;
                if let Some(params) = field("parameters") {
                    for p in params.named_children(&mut params.walk()) {
                        let id = match p.kind() {
                            "identifier" => Some(p),
                            _ => p.child_by_field_name("name").or_else(|| p.named_child(0)),
                        };
                        if let Some(id) = id
                            && id.kind() == "identifier"
                        {
                            let name = self.text(id);
                            let ty = p
                                .child_by_field_name("type")
                                .and_then(|v| self.infer(v, 0))
                                .or_else(|| {
                                    owner
                                        .filter(|_| matches!(name, "self" | "cls"))
                                        .map(Target::local)
                                });
                            self.bind(name, ty);
                        }
                        for key in ["type", "value"] {
                            if let Some(child) = p.child_by_field_name(key) {
                                self.walk(child, depth + 1);
                            }
                        }
                    }
                }
                for key in ["return_type", "body"] {
                    if let Some(child) = field(key) {
                        self.walk(child, depth + 1);
                    }
                }
                self.functions -= 1;
                self.bindings.pop();
                return;
            }
            "for_statement" | "for_in_clause" => {
                let right = field("right");
                let ty = right.and_then(|r| self.loop_element(r));
                for expr in n.children_by_field_name("right", &mut n.walk()) {
                    self.walk(expr, depth + 1);
                }
                if let Some(left) = field("left") {
                    self.bind_pattern(left, ty, depth + 1);
                }
                for key in ["body", "alternative"] {
                    if let Some(body) = field(key) {
                        self.walk(body, depth + 1);
                    }
                }
                return;
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                self.bindings.push(HashMap::new());
                for clause in n.named_children(&mut n.walk()) {
                    if matches!(clause.kind(), "for_in_clause" | "if_clause") {
                        self.walk(clause, depth + 1);
                    }
                }
                if let Some(body) = field("body") {
                    self.walk(body, depth + 1);
                }
                self.bindings.pop();
                return;
            }
            "with_item" | "except_clause" => {
                if let Some(value) = field("value")
                    && value.kind() == "as_pattern"
                    && let Some(alias) = value.child_by_field_name("alias")
                    && let Some(expr) = value.named_child(0)
                {
                    self.walk(expr, depth + 1);
                    // A context manager's __enter__ can return a different type.
                    let exception = n.kind() == "except_clause";
                    let ty = if exception { self.infer(expr, 0) } else { None };
                    self.bind_pattern(alias, ty, depth + 1);
                    if exception {
                        for child in n.named_children(&mut n.walk()) {
                            if child.kind() == "block" {
                                self.walk(child, depth + 1);
                            }
                        }
                        // Python clears the exception variable when leaving the handler.
                        self.bind(self.text(alias), None);
                    }
                    return;
                }
            }
            "assignment" => {
                let Some(left) = field("left") else {
                    return;
                };
                let target = field("type")
                    .or_else(|| field("right"))
                    .and_then(|v| self.infer(v, 0));
                for key in ["type", "right"] {
                    if let Some(child) = field(key) {
                        self.walk(child, depth + 1);
                    }
                }
                if left.kind() == "identifier" {
                    self.tag(left, true);
                    let key = self.text(left);
                    if let Some(class) = &mut self.class
                        && class.level == self.functions
                        && let Some(ty) = &target
                    {
                        class.fields.insert(key, ty.clone());
                    }
                    self.bind(key, target);
                } else if left.kind() == "attribute"
                    && left
                        .child_by_field_name("object")
                        .is_some_and(|o| self.text(o) == "self")
                    && let Some(attr) = left.child_by_field_name("attribute")
                {
                    self.tag(attr, true);
                    let key = self.text(attr);
                    if let Some(class) = &mut self.class {
                        if let Some(t) = target {
                            class.fields.insert(key, t);
                        } else {
                            class.fields.remove(key);
                        }
                    }
                } else {
                    self.walk(left, depth + 1);
                }
                return;
            }
            "call" => {
                if let Some(f) = field("function") {
                    self.call(f);
                }
            }
            "identifier" => {
                self.tag(n, false);
                return;
            }
            "keyword_argument" => {
                if let Some(value) = field("value") {
                    self.walk(value, depth + 1);
                }
                return;
            }
            _ => {}
        }
        for child in n.named_children(&mut n.walk()) {
            self.walk(child, depth + 1);
        }
    }
}

// Accept a final return of self with no other return or yield in the body.
fn returns_self(n: Node, source: &[u8]) -> bool {
    let Some(body) = n.child_by_field_name("body") else {
        return false;
    };
    let Some(last) = body
        .named_children(&mut body.walk())
        .filter(|c| c.kind() != "comment")
        .last()
    else {
        return false;
    };
    if last.kind() != "return_statement"
        || !last
            .named_child(0)
            .is_some_and(|v| v.kind() == "identifier" && v.utf8_text(source).ok() == Some("self"))
    {
        return false;
    }
    let mut cursor = body.walk();
    loop {
        if cursor.node() == last {
            return true;
        }
        if matches!(cursor.node().kind(), "return_statement" | "yield") {
            return false;
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
        }
    }
}

//! Java declarations and syntactic receiver types, independent of the checkout.
use crate::type_resolution::{MAX_STEPS, base as erased};
use crate::{modules::Link, parser::Tags};
use anyhow::{Context, Result};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

// Receiver chains and recursive generic types have different expansion costs.
const MAX_RECEIVER_STEPS: usize = 32;

pub(super) struct Extractor(Parser);

impl Extractor {
    pub(super) fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_java::LANGUAGE.into())?;
        Ok(Self(parser))
    }

    pub(super) fn collect(
        &mut self,
        bytes: &[u8],
        id: i64,
        tags: &mut Tags,
        links: &mut Vec<Link>,
    ) -> Result<()> {
        let Ok(source) = std::str::from_utf8(bytes) else {
            return Ok(());
        };
        let tree = self.0.parse(bytes, None).context("Java parse cancelled")?;
        let mut file = File {
            source,
            id,
            tags,
            links,
            contexts: Default::default(),
            chains: HashMap::new(),
            parameters: Vec::new(),
            superclass: String::new(),
            package: "",
            imports: HashMap::new(),
            statics: HashMap::new(),
            owner: String::new(),
            scopes: vec![],
            static_context: false,
            locals: vec![],
        };
        file.walk(tree.root_node(), 0);
        for (scopes, slot) in file.contexts.into_inner() {
            file.links.push(Link::JavaContext {
                blob: id,
                slot,
                scopes,
            });
        }
        for ((owner, factory, member), lines) in file.chains {
            file.links.push(Link::JavaChain {
                blob: id,
                owner,
                factory,
                member: member.into(),
                lines,
            });
        }
        Ok(())
    }
}

struct File<'a> {
    source: &'a str,
    id: i64,
    tags: &'a mut Tags,
    links: &'a mut Vec<Link>,
    contexts: std::cell::RefCell<HashMap<String, usize>>,
    chains: HashMap<(String, String, &'a str), Vec<u32>>,
    parameters: Vec<(&'a str, Option<usize>)>,
    superclass: String,
    package: &'a str,
    imports: HashMap<&'a str, &'a str>,
    statics: HashMap<&'a str, &'a str>,
    owner: String,
    scopes: Vec<Scope<'a>>,
    static_context: bool,
    locals: Vec<(&'a str, String)>,
}

#[derive(Default)]
struct Scope<'a> {
    owner: String,
    nested: Vec<&'a str>,
    fields: HashMap<&'a str, (String, bool)>,
    methods: HashMap<&'a str, bool>,
    inherits: bool,
    has_parents: bool,
    boundary: bool,
}

fn modifier(node: Node, keyword: &str) -> bool {
    node.named_children(&mut node.walk())
        .find(|n| n.kind() == "modifiers")
        .is_some_and(|m| m.children(&mut m.walk()).any(|c| c.kind() == keyword))
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    }
}

fn short(path: &str) -> &str {
    path.rsplit('.').next().unwrap()
}

fn container(ty: &str) -> Option<&str> {
    match ty.strip_prefix("java.util.")? {
        "List" | "ArrayList" | "LinkedList" => Some("List"),
        "Map"
        | "HashMap"
        | "LinkedHashMap"
        | "SortedMap"
        | "TreeMap"
        | "concurrent.ConcurrentMap"
        | "concurrent.ConcurrentHashMap" => Some("Map"),
        "Map.Entry" => Some("Entry"),
        "Optional" => Some("Optional"),
        "Iterator" => Some("Iterator"),
        "Set" | "Collection" => Some("Collection"),
        _ => None,
    }
}

// Split only the outer Map<K,V> comma. The key can itself be a container.
fn pair(args: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    for (i, c) in args.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => return Some((&args[..i], &args[i + 1..])),
            _ => {}
        }
    }
    None
}

pub(crate) fn library_result(ty: &str, step: &str) -> Option<String> {
    let (method, arity) = step
        .split_once('!')
        .map_or((step, None), |(name, args)| (name, Some(args.len())));
    let (name, args) = ty.strip_suffix('>')?.split_once('<')?;
    // Keep the element type in the chain until the receiver is known.
    // Only these overloads return the wrapper's single type argument.
    if matches!(
        (name, method, arity),
        (
            "java.util.concurrent.atomic.AtomicReference",
            "get",
            Some(0)
        ) | (
            "java.util.concurrent.atomic.AtomicReference",
            "getAndSet" | "getAndUpdate" | "updateAndGet",
            Some(1)
        ) | (
            "java.util.concurrent.Future" | "java.util.concurrent.CompletableFuture",
            "get",
            Some(0 | 2)
        ) | ("java.util.concurrent.CompletableFuture", "join", Some(0))
            | ("java.util.concurrent.CompletableFuture", "getNow", Some(1))
    ) {
        return (args != "?" && !args.is_empty() && pair(args).is_none()).then(|| args.to_owned());
    }
    let result = match (container(name)?, method) {
        ("Entry", "getKey") => pair(args)?.0,
        ("Entry", "getValue") | ("Map", "get" | "getOrDefault") => pair(args)?.1,
        ("List", "get" | "getFirst" | "getLast")
        | ("Optional", "get" | "orElse" | "orElseGet" | "orElseThrow")
        | ("Iterator", "next") => args,
        ("List" | "Collection", "iterator") => return Some(format!("java.util.Iterator<{args}>")),
        ("Map", "entrySet") => return Some(format!("java.util.Set<java.util.Map.Entry<{args}>>")),
        ("Map", "values") => return Some(format!("java.util.Collection<{}>", pair(args)?.1)),
        _ => return None,
    };
    (result != "?").then(|| result.to_owned())
}

impl<'a> File<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn emit(&mut self, node: Node, key: &str, def: bool) {
        if !key.is_empty() {
            self.tags
                .entry((key.to_owned(), def, self.id))
                .or_default()
                .push((node.start_position().row + 1) as u32);
        }
    }

    fn member(&mut self, node: Node, owner: &str, def: bool) {
        let name = self.text(node);
        self.emit(node, name, def);
        if let Some((ty, factory)) = owner.split_once('#') {
            self.chains
                .entry((ty.into(), factory.into(), name))
                .or_default()
                .push((node.start_position().row + 1) as u32);
            return;
        }
        if owner.starts_with("[]<") {
            return;
        }
        if !def && owner.starts_with('~') {
            self.chains
                .entry((owner.into(), String::new(), name))
                .or_default()
                .push((node.start_position().row + 1) as u32);
            return;
        }
        let owner = erased(owner);
        if !owner.is_empty() {
            self.emit(node, &join(short(owner), name), def);
            if owner.contains('.') {
                self.emit(node, &join(owner, name), def);
            }
        }
    }

    fn qualify(&self, name: &str) -> String {
        let first = name.split('.').next().unwrap();
        for scope in self.scopes.iter().rev() {
            if scope.nested.contains(&first) {
                return join(&scope.owner, name);
            }
            if short(&scope.owner) == first {
                return format!("{}{}", scope.owner, &name[first.len()..]);
            }
        }
        if let Some(path) = self.imports.get(first) {
            format!("{path}{}", &name[first.len()..])
        } else if first == short(&self.owner) {
            format!("{}{}", self.owner, &name[first.len()..])
        } else if first.chars().next().is_some_and(char::is_uppercase) {
            join(self.package, name)
        } else {
            name.to_owned()
        }
    }

    // A member type inherited by the current class can shadow a package
    // type or import. Keep the fallback and defer the choice to the snapshot.
    fn deferred(&self, name: &str) -> String {
        let ty = self.qualify(name);
        if name.contains('.')
            || !name.starts_with(char::is_uppercase)
            || self.scopes.last().is_none_or(|s| s.owner != self.owner)
        {
            return ty;
        }
        let mut scopes = String::new();
        for s in self.scopes.iter().rev() {
            if s.nested.contains(&name) || short(&s.owner) == name {
                break;
            }
            if s.has_parents {
                scopes.push('|');
                scopes.push_str(&s.owner);
            }
        }
        if scopes.is_empty() {
            return ty;
        }
        scopes.insert_str(0, self.package);
        let mut contexts = self.contexts.borrow_mut();
        let next = contexts.len();
        let slot = contexts.entry(scopes).or_insert(next);
        if ty == join(self.package, name) {
            format!("~{slot}|{name}")
        } else {
            format!("~{slot}|={ty}")
        }
    }

    fn ty(&self, node: Node) -> String {
        self.type_name(node, 0)
    }

    fn type_name(&self, node: Node, depth: usize) -> String {
        let raw = erased(self.text(node)).trim();
        if node.kind() == "array_type" {
            let Some(element) = node.child_by_field_name("element") else {
                return String::new();
            };
            if node.has_error()
                || !matches!(
                    element.kind(),
                    "type_identifier" | "generic_type" | "scoped_type_identifier"
                )
                || !node.child_by_field_name("dimensions").is_some_and(|d| {
                    d.children(&mut d.walk())
                        .filter(|c| c.kind() == "[")
                        .count()
                        == 1
                })
            {
                return String::new();
            }
            return format!("[]<{}>", self.type_name(element, depth));
        }
        if raw == "var" || raw.ends_with("[]") {
            return String::new();
        }
        if let Some((_, slot)) = self.parameters.iter().rev().find(|(name, _)| *name == raw) {
            return slot.map_or_else(|| "?".into(), |i| format!("@{i}"));
        }
        let base = if depth == 0 {
            self.deferred(raw)
        } else {
            self.qualify(raw)
        };
        if node.kind() != "generic_type" || depth >= MAX_STEPS {
            return base;
        }
        let Some(args) = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "type_arguments")
        else {
            return base;
        };
        let types: Vec<_> = args
            .named_children(&mut args.walk())
            .filter(|t| !t.is_extra())
            .map(|t| match t.kind() {
                "type_identifier" | "scoped_type_identifier" | "generic_type" => {
                    self.type_name(t, depth + 1)
                }
                _ => "?".to_string(),
            })
            .collect();
        let valid = match container(&base) {
            Some("Entry" | "Map") => types.len() == 2,
            Some(_) => types.len() == 1,
            None => !types.is_empty(),
        };
        if !valid {
            return base;
        }
        format!("{base}<{}>", types.join(","))
    }

    fn call_owner(&self, node: Node, name: Node, depth: usize) -> String {
        if let Some(obj) = node.child_by_field_name("object") {
            return self.receiver_at(obj, depth);
        }
        let mut restricted = self.static_context;
        for scope in self.scopes.iter().rev() {
            if let Some(is_static) = scope.methods.get(self.text(name)) {
                return if restricted && !is_static {
                    String::new()
                } else {
                    scope.owner.clone()
                };
            }
            restricted |= scope.boundary;
        }
        self.statics
            .get(self.text(name))
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.owner.clone())
    }

    fn field(&self, name: &str, this_only: bool) -> Option<(&str, String)> {
        let mut restricted = self.static_context;
        let mut inherited = None;
        for scope in self.scopes.iter().rev() {
            if let Some((ty, is_static)) = scope.fields.get(name) {
                if restricted && !is_static {
                    return None;
                }
                return Some((&scope.owner, ty.clone()));
            }
            if scope.inherits && !restricted && inherited.is_none() {
                inherited = Some(scope.owner.as_str());
            }
            if this_only {
                break;
            }
            restricted |= scope.boundary;
        }
        if !this_only && let Some(owner) = self.statics.get(name) {
            return Some((owner, format!("{owner}#%:{name}")));
        }
        inherited.map(|owner| (owner, format!("{owner}#%{name}")))
    }

    // Unknown arguments remain compatible with any parameter. Encode only
    // disjoint literal categories, never arbitrary class names or expressions.
    // S, C, N and B are literal families. R cannot accept any of them.
    // Keep unknowns open, including Object, interfaces and type variables.
    fn parameter_shape(&self, arg: Node) -> char {
        let Some(ty) = arg.child_by_field_name("type") else {
            return '?';
        };
        if ty.kind() == "array_type" || arg.child_by_field_name("dimensions").is_some() {
            return 'R';
        }
        let raw = erased(self.text(ty)).trim();
        if self.parameters.iter().any(|(name, _)| *name == raw) {
            return '?';
        }
        let name = self.imports.get(raw).copied().unwrap_or(raw);
        match name.strip_prefix("java.lang.").unwrap_or(name) {
            "String" => 'S',
            "Class" => 'C',
            "int" | "long" | "float" | "double" | "short" | "byte" | "Number" | "Integer"
            | "Long" | "Double" | "Float" | "Short" | "Byte" => 'N',
            "boolean" | "Boolean" => 'B',
            // These classes are unrelated to the recognized literal types,
            // even after boxing. Character literals and null remain unknown.
            "StackTraceElement" | "Throwable" | "Exception" | "RuntimeException" | "Error"
            | "Thread" | "StringBuffer" | "StringBuilder" | "Character" | "Void"
            | "ClassLoader" | "Enum" | "Record" => 'R',
            _ => '?',
        }
    }

    fn shape(&self, list: Node, declaration: bool) -> String {
        if !declaration && list.has_error() {
            return String::new();
        }
        let mut shape = String::from("!");
        for arg in list.named_children(&mut list.walk()) {
            // Annotated varargs can appear as ERROR nodes. Preserve known
            // leading parameters and leave the remaining arity unconstrained.
            if declaration && arg.has_error() {
                shape.push('*');
                break;
            }
            if arg.is_extra() {
                continue;
            }
            let code = if declaration {
                if arg.kind() == "receiver_parameter" {
                    continue;
                }
                if arg.kind() == "spread_parameter" {
                    shape.push('*');
                    break;
                }
                self.parameter_shape(arg)
            } else {
                match arg.kind() {
                    "string_literal" => 'S',
                    "class_literal" => 'C',
                    "decimal_integer_literal"
                    | "hex_integer_literal"
                    | "binary_integer_literal"
                    | "octal_integer_literal" => 'N',
                    "true" | "false" => 'B',
                    _ => '?',
                }
            };
            shape.push(code);
        }
        shape
    }

    fn invocation(&self, call: Node) -> String {
        call.child_by_field_name("arguments")
            .map(|list| self.shape(list, false))
            .unwrap_or_default()
    }

    fn returns(&mut self, name: Node, result: String) {
        self.record_signature(self.text(name).into(), result)
    }

    fn record_signature(&mut self, method: String, result: String) {
        if !self.owner.is_empty() {
            self.links.push(Link::JavaReturn {
                blob: self.id,
                owner: self.owner.clone(),
                method,
                result,
            });
        }
    }

    fn receiver(&self, node: Node) -> String {
        self.receiver_at(node, 0)
    }

    // Count both fields and calls to bound alternating chains like a.b().c.d().
    fn receiver_at(&self, node: Node, depth: usize) -> String {
        if depth > MAX_RECEIVER_STEPS {
            return String::new();
        }
        let name = self.text(node);
        match node.kind() {
            "method_invocation" => {
                let Some(method) = node.child_by_field_name("name") else {
                    return String::new();
                };
                let owner = self.call_owner(node, method, depth + 1);
                if owner.is_empty() || owner.matches('#').count() >= MAX_RECEIVER_STEPS {
                    return String::new();
                }
                let step = format!("{}{}", self.text(method), self.invocation(node));
                library_result(&owner, &step).unwrap_or_else(|| format!("{owner}#{step}"))
            }
            "parenthesized_expression" if !node.has_error() => node
                .named_children(&mut node.walk())
                .find(|n| !n.is_extra())
                .map(|n| self.receiver_at(n, depth + 1))
                .unwrap_or_default(),
            "cast_expression" if !node.has_error() => {
                let mut cursor = node.walk();
                let mut types = node.children_by_field_name("type", &mut cursor);
                match (types.next(), types.next()) {
                    (Some(ty), None) => self.ty(ty),
                    _ => String::new(),
                }
            }
            "array_access" if !node.has_error() => {
                let Some(array) = node.child_by_field_name("array") else {
                    return String::new();
                };
                let owner = self.receiver_at(array, depth + 1);
                if owner.is_empty() || owner.matches('#').count() >= MAX_RECEIVER_STEPS {
                    return String::new();
                }
                format!("{owner}#[]")
            }
            "this" => self.owner.clone(),
            "super" => self.superclass.clone(),
            "object_creation_expression" => node
                .child_by_field_name("type")
                .map(|t| self.ty(t))
                .unwrap_or_default(),
            "identifier" => {
                if let Some((_, ty)) = self.locals.iter().rev().find(|(n, _)| *n == name) {
                    return ty.clone();
                }
                if let Some((_, ty)) = self.field(name, false)
                    && (!ty.contains("#%")
                        || ty.contains("#%:")
                        || !name.starts_with(char::is_uppercase))
                {
                    return ty;
                }
                if name.starts_with(char::is_uppercase) {
                    return self.deferred(name);
                }
                String::new()
            }
            "field_access" => {
                let (Some(obj), Some(id)) = (
                    node.child_by_field_name("object"),
                    node.child_by_field_name("field"),
                ) else {
                    return String::new();
                };
                let field = self.text(id);
                if obj.kind() == "this" {
                    return self
                        .field(field, true)
                        .map(|(_, ty)| ty)
                        .unwrap_or_default();
                }
                let prefix = self.text(obj);
                // In a subclass even an unknown identifier could be an inherited
                // field. Do not let that guess consume a qualified package name.
                if field.starts_with(char::is_uppercase)
                    && prefix.split('.').all(|s| {
                        !matches!(s, "super" | "this")
                            && s.starts_with(char::is_lowercase)
                            && s.chars()
                                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
                    })
                    && let Some(first) = prefix.split('.').next()
                    && !self.locals.iter().any(|(id, _)| *id == first)
                    && !self.scopes.iter().any(|s| s.fields.contains_key(first))
                    && !self.statics.contains_key(first)
                {
                    return join(prefix, field);
                }
                let owner = self.receiver_at(obj, depth + 1);
                if owner.is_empty() || owner.matches('#').count() >= MAX_RECEIVER_STEPS {
                    return String::new();
                }
                let type_qualifier = matches!(obj.kind(), "identifier" | "field_access")
                    && short(prefix).starts_with(char::is_uppercase)
                    && !self.locals.iter().any(|(id, _)| *id == prefix)
                    && owner == self.deferred(prefix);
                if type_qualifier {
                    // Private static members are only available in lexical scopes.
                    if let Some((ty, true)) = self
                        .scopes
                        .iter()
                        .rev()
                        .find(|s| s.owner == owner)
                        .and_then(|s| s.fields.get(field))
                    {
                        return ty.clone();
                    }
                    format!("{owner}#%:{field}")
                } else {
                    format!("{owner}#%{field}")
                }
            }
            "generic_type" | "type_identifier" | "scoped_type_identifier" => self.ty(node),
            _ => String::new(),
        }
    }

    // Fields are visible throughout the class, even before their declaration.
    fn collect_fields(&mut self, body: Node) {
        let mut fields = HashMap::new();
        let mut methods = HashMap::<_, bool>::new();
        self.static_context = false;
        let mut declarations: Vec<_> = body.named_children(&mut body.walk()).collect();
        if let Some(group) = declarations
            .last()
            .copied()
            .filter(|n| n.kind() == "enum_body_declarations")
        {
            declarations.extend(group.named_children(&mut group.walk()));
        }
        for decl in declarations {
            if decl.kind() == "enum_constant"
                && let Some(id) = decl.child_by_field_name("name")
            {
                let key = self.text(id);
                fields.insert(key, (self.owner.clone(), true));
                self.links.push(Link::JavaReturn {
                    blob: self.id,
                    owner: self.owner.clone(),
                    method: format!("%{key}"),
                    result: format!("+{}", self.owner),
                });
            }
            if decl.kind() == "method_declaration"
                && let Some(id) = decl.child_by_field_name("name")
            {
                *methods.entry(self.text(id)).or_default() |= modifier(decl, "static");
            }
            if !matches!(decl.kind(), "field_declaration" | "constant_declaration") {
                continue;
            }
            let Some(ty) = decl.child_by_field_name("type") else {
                continue;
            };
            for var in decl.children_by_field_name("declarator", &mut decl.walk()) {
                if let Some(id) = var.child_by_field_name("name") {
                    let value = self.ty(ty);
                    let is_static =
                        modifier(decl, "static") || decl.kind() == "constant_declaration";
                    fields.insert(self.text(id), (value.clone(), is_static));
                    if !modifier(decl, "private") {
                        self.links.push(Link::JavaReturn {
                            blob: self.id,
                            owner: self.owner.clone(),
                            method: format!("%{}", self.text(id)),
                            // A leading plus distinguishes static fields from instance fields.
                            result: if is_static {
                                format!("+{value}")
                            } else {
                                value
                            },
                        });
                    }
                }
            }
        }
        let scope = self.scopes.last_mut().unwrap();
        scope.methods = methods;
        scope.fields = fields;
    }

    // Class slots are positional so a renamed type variable keeps its meaning.
    // Method parameters shadow class parameters but require call-site inference.
    fn bind_parameters(&mut self, node: Node, class: bool) {
        let Some(params) = node.child_by_field_name("type_parameters") else {
            return;
        };
        for (index, param) in params
            .named_children(&mut params.walk())
            .filter(|n| n.kind() == "type_parameter")
            .enumerate()
        {
            if let Some(id) = param
                .named_children(&mut param.walk())
                .find(|n| n.kind() == "type_identifier")
            {
                self.parameters
                    .push((self.text(id), class.then_some(index)));
            }
        }
    }

    // Synthetic signatures share the snapshot-aware method return index.
    fn signature(&mut self, method: String, ty: Node) {
        let result = self.ty(ty);
        if !result.is_empty() {
            self.record_signature(method, result);
        }
    }

    fn bounds(&mut self, node: Node) {
        let Some(params) = node.child_by_field_name("type_parameters") else {
            return;
        };
        for (i, param) in params
            .named_children(&mut params.walk())
            .filter(|n| n.kind() == "type_parameter")
            .enumerate()
        {
            if let Some(bound) = param
                .named_children(&mut param.walk())
                .find(|n| n.kind() == "type_bound")
                && bound.named_child_count() == 1
                && let Some(t) = bound.named_child(0)
            {
                self.signature(format!("@{i}"), t);
            }
        }
    }

    fn sam(&mut self, node: Node, body: Node) {
        let mut cursor = body.walk();
        let mut methods = body.named_children(&mut cursor).filter(|m| {
            m.kind() == "method_declaration" && m.child_by_field_name("body").is_none()
        });
        // Only forward through a single parent without additional abstract methods.
        if let Some(ext) = node
            .named_children(&mut node.walk())
            .find(|c| c.kind() == "extends_interfaces")
        {
            if methods.next().is_some() {
                return;
            }
            let Some(list) = ext
                .named_children(&mut ext.walk())
                .find(|n| n.kind() == "type_list")
            else {
                return;
            };
            let mut cursor = list.walk();
            let mut parents = list.named_children(&mut cursor).filter(|n| !n.is_extra());
            let Some(parent) = parents.next() else { return };
            if parents.next().is_some() {
                return;
            }
            self.signature("%sam:parent".into(), parent);
            for method in body.named_children(&mut body.walk()) {
                if method.kind() == "method_declaration"
                    && modifier(method, "default")
                    && let Some(id) = method.child_by_field_name("name")
                    && let Some(params) = method.child_by_field_name("parameters")
                {
                    let arity = Self::parameters_of(params).len();
                    self.record_signature(format!("%sam:default:{arity}"), self.text(id).into());
                }
            }
            return;
        }
        let Some(m) = methods.next() else { return };
        if methods.next().is_some() || m.child_by_field_name("type_parameters").is_some() {
            return;
        }
        let Some(params) = m.child_by_field_name("parameters") else {
            return;
        };
        let args = Self::parameters_of(params);
        if let Some(id) = m.child_by_field_name("name") {
            self.record_signature(format!("%sam:name:{}", args.len()), self.text(id).into());
        }
        for (i, arg) in args.iter().enumerate() {
            if arg.kind() == "formal_parameter"
                && let Some(t) = arg.child_by_field_name("type")
            {
                self.signature(format!("%sam:{}:{i}", args.len()), t);
            }
        }
    }

    fn parameters_of(params: Node<'_>) -> Vec<Node<'_>> {
        params
            .named_children(&mut params.walk())
            .filter(|p| !p.is_extra() && p.kind() != "receiver_parameter")
            .collect()
    }

    // Keep positions even for primitive arguments. The functional interface
    // may be declared in another blob or change in a later revision.
    fn argument_types(&mut self, name: Node, params: Node) {
        let args = Self::parameters_of(params);
        if args.iter().any(|p| p.kind() != "formal_parameter") {
            return;
        }
        for (i, arg) in args.iter().enumerate() {
            if arg.child_by_field_name("dimensions").is_none()
                && let Some(ty) = arg.child_by_field_name("type")
                && matches!(
                    ty.kind(),
                    "type_identifier" | "generic_type" | "scoped_type_identifier"
                )
            {
                self.signature(format!("%arg:{}:{}:{i}", self.text(name), args.len()), ty);
            }
        }
    }

    fn lambda_target(&self, lambda: Node) -> Option<String> {
        let mut expr = lambda;
        let mut parent = lambda.parent()?;
        while parent.kind() == "parenthesized_expression" {
            expr = parent;
            parent = parent.parent()?;
        }
        let decl = match parent.kind() {
            "cast_expression" => parent,
            "argument_list" => {
                let args = Self::parameters_of(parent);
                let i = args.iter().position(|n| *n == expr)?;
                let call = parent.parent()?;
                if call.kind() != "method_invocation" {
                    return None;
                }
                let name = call.child_by_field_name("name")?;
                let owner = self.call_owner(call, name, 0);
                if owner.is_empty() || owner.matches('#').count() + 2 > MAX_RECEIVER_STEPS {
                    return None;
                }
                return Some(format!(
                    "{owner}#%arg:{}:{}:{i}",
                    self.text(name),
                    args.len()
                ));
            }
            "variable_declarator" => parent.parent()?,
            "return_statement" => loop {
                parent = parent.parent()?;
                match parent.kind() {
                    "method_declaration" => break parent,
                    "lambda_expression" | "constructor_declaration" | "class_body" => return None,
                    _ => {}
                }
            },
            _ => return None,
        };
        let ty = self.ty(decl.child_by_field_name("type")?);
        (!ty.is_empty()).then_some(ty)
    }

    fn parents(&mut self, node: Node) {
        for clause in node.named_children(&mut node.walk()) {
            let interface = match clause.kind() {
                "superclass" => false,
                "super_interfaces" | "extends_interfaces" => true,
                _ => continue,
            };
            let Some(list) = (if interface {
                clause
                    .named_children(&mut clause.walk())
                    .find(|c| c.kind() == "type_list")
            } else {
                Some(clause)
            }) else {
                continue;
            };
            for ty in list
                .named_children(&mut list.walk())
                .filter(|n| !n.is_extra())
            {
                let parent = self.ty(ty);
                if parent.is_empty() {
                    continue;
                }
                if !interface {
                    self.superclass = parent.clone();
                }
                self.links.push(Link::JavaParent {
                    blob: self.id,
                    child: self.owner.clone(),
                    parent,
                    interface,
                });
            }
        }
    }

    fn walk(&mut self, n: Node, depth: usize) {
        if depth >= 128 {
            return;
        }
        let field = |s| n.child_by_field_name(s);
        let name = field("name");
        let saved = self.locals.len();
        let parameter_count = self.parameters.len();
        let mut restore = None;
        let scope_count = self.scopes.len();
        let was_static = self.static_context;
        if matches!(
            n.kind(),
            "static_initializer"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "annotation_type_declaration"
        ) || (matches!(
            n.kind(),
            "class_declaration" | "method_declaration" | "field_declaration"
        ) && modifier(n, "static"))
            || n.parent().is_some_and(|p| p.kind() == "interface_body")
                && n.kind() == "class_declaration"
        {
            self.static_context = true;
        }
        match n.kind() {
            "package_declaration" | "import_declaration" => {
                if let Some(path) = n
                    .named_children(&mut n.walk())
                    .find(|c| matches!(c.kind(), "identifier" | "scoped_identifier"))
                {
                    let text = self.text(path);
                    if n.kind() == "package_declaration" {
                        self.package = text;
                    } else if !n
                        .named_children(&mut n.walk())
                        .any(|c| c.kind() == "asterisk")
                    {
                        if n.children(&mut n.walk()).any(|c| c.kind() == "static") {
                            if let Some((owner, method)) = text.rsplit_once('.') {
                                self.statics.insert(method, owner);
                            }
                        } else {
                            self.imports.insert(short(text), text);
                        }
                    }
                }
                return;
            }
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration" => {
                let Some(name) = name else { return };
                let path = join(
                    if self.owner.is_empty() {
                        self.package
                    } else {
                        &self.owner
                    },
                    self.text(name),
                );
                self.emit(name, self.text(name), true);
                if path.contains('.') {
                    self.emit(name, &path, true);
                }
                if !self.owner.is_empty() {
                    if n.parent().is_some_and(|p| {
                        matches!(
                            p.kind(),
                            "class_body" | "interface_body" | "enum_body_declarations"
                        )
                    }) {
                        let access = if modifier(n, "private") {
                            "-"
                        } else if modifier(n, "public")
                            || modifier(n, "protected")
                            || n.parent().is_some_and(|p| p.kind() == "interface_body")
                        {
                            "+"
                        } else {
                            self.package
                        };
                        self.links.push(Link::JavaNested {
                            blob: self.id,
                            owner: self.owner.clone(),
                            name: self.text(name).into(),
                            access: access.into(),
                        });
                    }
                    self.emit(name, &join(short(&self.owner), self.text(name)), true);
                }
                restore = Some((
                    std::mem::replace(&mut self.owner, path),
                    std::mem::take(&mut self.superclass),
                    std::mem::take(&mut self.parameters),
                ));
                self.bind_parameters(n, true);
                self.parents(n);
                if let Some(body) = field("body") {
                    // Collect direct member types before resolving forward references.
                    let nested = body
                        .named_children(&mut body.walk())
                        .filter(|c| {
                            matches!(
                                c.kind(),
                                "interface_declaration"
                                    | "class_declaration"
                                    | "enum_declaration"
                                    | "record_declaration"
                                    | "annotation_type_declaration"
                            )
                        })
                        .filter_map(|c| c.child_by_field_name("name"))
                        .map(|id| self.text(id))
                        .collect();
                    self.scopes.push(Scope {
                        owner: self.owner.clone(),
                        nested,
                        inherits: !self.superclass.is_empty(),
                        has_parents: n.named_children(&mut n.walk()).any(|n| {
                            matches!(
                                n.kind(),
                                "superclass" | "super_interfaces" | "extends_interfaces"
                            )
                        }),
                        boundary: self.static_context,
                        ..Scope::default()
                    });
                    self.bounds(n);
                    if n.kind() == "interface_declaration" {
                        self.sam(n, body);
                    }
                    self.collect_fields(body);
                }
            }
            "class_body"
                if n.parent().is_some_and(|p| {
                    matches!(p.kind(), "object_creation_expression" | "enum_constant")
                }) =>
            {
                // Anonymous implementations must not add methods to the enclosing type.
                self.scopes.push(Scope::default());
                restore = Some((
                    std::mem::take(&mut self.owner),
                    std::mem::take(&mut self.superclass),
                    std::mem::take(&mut self.parameters),
                ));
            }
            "method_declaration" | "annotation_type_element_declaration" | "enum_constant" => {
                if let Some(name) = name {
                    if n.kind() == "method_declaration" {
                        self.bind_parameters(n, false);
                        let result = field("type")
                            .filter(|t| {
                                matches!(
                                    t.kind(),
                                    "type_identifier"
                                        | "generic_type"
                                        | "scoped_type_identifier"
                                        | "array_type"
                                )
                            })
                            .map(|t| self.ty(t))
                            .unwrap_or_default();
                        let params = field("parameters")
                            .map(|p| {
                                self.argument_types(name, p);
                                self.shape(p, true)
                            })
                            .unwrap_or_default();
                        self.returns(name, format!("{params}:{result}"));
                    }
                    self.member(name, &self.owner.clone(), true);
                }
            }
            "constructor_declaration" | "compact_constructor_declaration" => {
                self.bind_parameters(n, false);
                if let Some(name) = name {
                    self.constructor(name, &self.owner.clone(), true);
                }
            }
            "variable_declarator" => {
                if let (Some(parent), Some(id)) = (n.parent(), name) {
                    if matches!(parent.kind(), "field_declaration" | "constant_declaration") {
                        self.member(id, &self.owner.clone(), true);
                    } else if let Some(t) = parent.child_by_field_name("type") {
                        let ty = if self.text(t) == "var" {
                            field("value").map(|v| self.receiver(v)).unwrap_or_default()
                        } else {
                            self.ty(t)
                        };
                        self.locals.push((self.text(id), ty));
                    }
                }
            }
            "formal_parameter"
            | "enhanced_for_statement"
            | "resource"
            | "catch_formal_parameter" => {
                if let Some(id) = name {
                    let ty = field("type").map(|t| self.ty(t)).unwrap_or_default();
                    if n.parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|p| p.kind() == "record_declaration")
                    {
                        self.returns(id, ty.clone());
                        let key = self.text(id);
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.fields.insert(key, (ty, false));
                        }
                        self.member(id, &self.owner.clone(), true);
                    } else {
                        self.locals.push((self.text(id), ty));
                    }
                }
            }
            "lambda_expression" => {
                if let Some(params) = field("parameters") {
                    let ids: Vec<_> = match params.kind() {
                        "identifier" => vec![params],
                        "inferred_parameters" => params
                            .named_children(&mut params.walk())
                            .filter(|id| id.kind() == "identifier")
                            .collect(),
                        _ => vec![],
                    };
                    let target = self.lambda_target(n);
                    for (i, id) in ids.iter().enumerate() {
                        let ty = target
                            .as_ref()
                            .map(|t| format!("{t}#%sam:{}:{i}", ids.len()))
                            .unwrap_or_default();
                        self.locals.push((self.text(*id), ty));
                    }
                }
            }
            "method_invocation" => {
                if let Some(name) = name {
                    let mut owner = self.call_owner(n, name, 0);
                    if !owner.is_empty() {
                        owner.push('#');
                        owner.push_str(&self.invocation(n));
                    }
                    self.member(name, &owner, false);
                }
            }
            "method_reference" => {
                if let (Some(obj), Some(method)) =
                    (n.named_child(0), n.children(&mut n.walk()).last())
                {
                    let owner = self.receiver(obj);
                    match method.kind() {
                        "identifier" => self.member(method, &owner, false),
                        "new" => self.constructor(obj, &owner, false),
                        _ => {}
                    }
                }
            }
            "field_access" => {
                if let (Some(obj), Some(id)) = (field("object"), field("field")) {
                    self.member(id, &self.receiver(obj), false);
                }
            }
            "object_creation_expression" => {
                if let Some(t) = field("type") {
                    self.constructor(t, &self.ty(t), false);
                }
            }
            "scoped_type_identifier" => {
                // The last component belongs to this path, even when a different
                // type with the same simple name is imported in the file.
                if let Some(id) = n.named_children(&mut n.walk()).last() {
                    self.emit(id, self.text(id), false);
                    self.emit(id, &self.qualify(self.text(n)), false);
                }
                return;
            }
            "type_identifier" | "marker_annotation" | "annotation" => {
                let id = name.unwrap_or(n);
                let raw = self.text(id);
                let path = self.qualify(raw);
                self.emit(id, short(raw), false);
                if path.contains('.') {
                    self.emit(id, &path, false);
                }
            }
            "identifier" => {
                let key = self.text(n);
                if let Some(parent) = n.parent()
                    && parent.child_by_field_name("name") != Some(n)
                    && parent.child_by_field_name("field") != Some(n)
                    && !self.locals.iter().any(|(id, _)| *id == key)
                {
                    if let Some((owner, ty)) = self.field(key, false)
                        && (!ty.contains("#%")
                            || parent.child_by_field_name("object") == Some(n)
                                && !key.starts_with(char::is_uppercase))
                    {
                        let owner = owner.to_owned();
                        self.member(n, &owner, false);
                    } else if let Some(owner) = self.statics.get(key) {
                        self.member(n, owner, false);
                    } else if key.starts_with(char::is_uppercase) {
                        self.emit(n, key, false);
                        self.emit(n, &self.qualify(key), false);
                    }
                }
                return;
            }
            _ => {}
        }
        for child in n.named_children(&mut n.walk()) {
            self.walk(child, depth + 1);
        }
        self.scopes.truncate(scope_count);
        self.static_context = was_static;
        if let Some((owner, superclass, parameters)) = restore {
            self.parameters = parameters;
            self.superclass = superclass;
            self.owner = owner;
        }
        self.parameters.truncate(parameter_count);
        if matches!(
            n.kind(),
            "block"
                | "constructor_body"
                | "method_declaration"
                | "constructor_declaration"
                | "lambda_expression"
                | "for_statement"
                | "enhanced_for_statement"
                | "catch_clause"
                | "try_with_resources_statement"
        ) {
            self.locals.truncate(saved);
        }
    }

    fn constructor(&mut self, node: Node, owner: &str, def: bool) {
        let owner = erased(owner);
        if !def && owner.starts_with('~') {
            let name = erased(self.text(node)).trim();
            self.emit(node, &join(name, name), false);
            self.chains
                .entry((owner.into(), "%new".into(), name))
                .or_default()
                .push((node.start_position().row + 1) as u32);
            return;
        }
        if !owner.is_empty() {
            let name = short(owner);
            self.emit(node, &join(name, name), def);
            if owner.contains('.') {
                self.emit(node, &join(owner, name), def);
            }
        }
    }
}

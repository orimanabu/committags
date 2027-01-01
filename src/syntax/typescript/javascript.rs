//! JavaScript-specific bindings for the shared scope visitor.
use super::{Node, Result, Target, Visitor};

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

impl<'a> Visitor<'a> {
    fn required(&self, call: Node) -> Option<&'a str> {
        if call.kind() != "call_expression"
            || self.text(call.child_by_field_name("function")?) != "require"
            || self.bindings.iter().any(|(name, _)| *name == "require")
        {
            return None;
        }
        let args = call.child_by_field_name("arguments")?;
        let path = args.named_child(0)?;
        (args.named_child_count() == 1 && path.kind() == "string")
            .then(|| self.text(path).trim_matches(['\'', '"']))
    }

    fn doc(&self, node: Node) -> Option<&'a str> {
        let mut item = node;
        while let Some(p) = item.parent().filter(|p| {
            matches!(
                p.kind(),
                "export_statement"
                    | "lexical_declaration"
                    | "variable_declaration"
                    | "expression_statement"
                    | "assignment_expression"
                    | "variable_declarator"
            )
        }) {
            item = p;
        }
        let prev = item.prev_named_sibling()?;
        (prev.kind() == "comment").then(|| self.text(prev).strip_prefix("/**"))?
    }

    fn doc_type(&self, name: &'a str) -> Option<Target<'a>> {
        let name = name.strip_prefix('?').unwrap_or(name);
        let name = name
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(name);
        if !name.contains('|') {
            return self.doc_atom(name.trim());
        }
        let mut alternatives = Vec::new();
        for (i, part) in name.split('|').enumerate() {
            if i >= 8 {
                return None;
            }
            let part = part.trim();
            if matches!(
                part,
                "null" | "undefined" | "void" | "boolean" | "number" | "string"
            ) {
                continue;
            }
            let ty = self.doc_atom(part)?.ty();
            if !alternatives.contains(&ty) {
                alternatives.push(ty);
            }
        }
        if alternatives.is_empty() {
            return None;
        }
        let mut target = Target::new("", "%Union");
        target.args = format!("<{}>", alternatives.join(","));
        Some(target)
    }

    fn doc_atom(&self, name: &'a str) -> Option<Target<'a>> {
        if name == "this" {
            return self.owner.clone();
        }
        let container = name.strip_suffix("[]").map(|t| ("%Array", t)).or_else(|| {
            let (outer, inner) = name.strip_suffix('>')?.split_once('<')?;
            let kind = match outer.trim_end_matches('.') {
                "Array" | "ReadonlyArray" => "%Array",
                "Promise" => "%Promise",
                _ => return None,
            };
            if self.binding(outer.trim_end_matches('.')).is_some() {
                return None;
            }
            Some((kind, inner))
        });
        if let Some((kind, inner)) = container {
            let inner = inner.trim();
            if !identifier(inner) {
                return None;
            }
            let mut target = Target::new("", kind);
            target.args = format!("<{}>", self.doc_atom(inner)?.ty());
            return Some(target);
        }
        if !identifier(name) {
            return None;
        }
        if let Some((_, binding)) = self.bindings.iter().rev().find(|(s, _)| *s == name) {
            return binding.clone();
        }
        name.starts_with(char::is_uppercase)
            .then(|| Target::new(crate::type_resolution::JSDOC_SOURCE, name))
    }

    // Resolve constructors in module scope after imports and classes are
    // known. Keep these separate from bindings used during module execution.
    pub(super) fn collect_js_constants(&mut self, program: Node) {
        for item in program.named_children(&mut program.walk()) {
            let decl = item.child_by_field_name("declaration").unwrap_or(item);
            if decl.kind() != "lexical_declaration"
                || !decl
                    .child_by_field_name("kind")
                    .is_some_and(|k| k.kind() == "const")
            {
                continue;
            }
            for var in decl.named_children(&mut decl.walk()) {
                if let Some(name) = var.child_by_field_name("name")
                    && name.kind() == "identifier"
                    && let Some(value) = var.child_by_field_name("value")
                    && value.kind() == "new_expression"
                    && value
                        .child_by_field_name("constructor")
                        .is_some_and(|n| n.kind() == "identifier")
                    && let Some(target) = self.js_variable(var, name)
                {
                    self.js_constants.insert(self.text(name), target);
                }
            }
        }
    }

    // Hide forward candidates even before a local declaration executes.
    // Visit binding positions only, not property keys or default values.
    pub(super) fn shadow_constants(&mut self, pattern: Node) {
        if self.js_constants.is_empty() {
            return;
        }
        Self::binding_names(pattern, |n| {
            let name = self.text(n);
            if self.js_constants.contains_key(name) {
                self.bindings.push((name, None));
            }
        });
    }

    fn binding_names(pattern: Node, mut visit: impl FnMut(Node)) {
        let mut pending = vec![pattern];
        while let Some(n) = pending.pop() {
            match n.kind() {
                "identifier" | "shorthand_property_identifier_pattern" => {
                    visit(n);
                }
                "variable_declarator" => pending.extend(n.child_by_field_name("name")),
                "pair_pattern" => pending.extend(n.child_by_field_name("value")),
                "assignment_pattern" | "object_assignment_pattern" => {
                    pending.extend(n.child_by_field_name("left"));
                }
                "formal_parameters"
                | "array_pattern"
                | "object_pattern"
                | "rest_pattern"
                | "lexical_declaration"
                | "variable_declaration" => pending.extend(n.named_children(&mut n.walk())),
                _ => {}
            }
        }
    }

    // Computed names execute at class definition time, unlike method bodies.
    pub(super) fn in_class_method(mut node: Node) -> bool {
        while let Some(parent) = node.parent() {
            if parent.kind() == "method_definition"
                && parent.child_by_field_name("body") == Some(node)
                && parent.parent().is_some_and(|p| p.kind() == "class_body")
            {
                return true;
            }
            node = parent;
        }
        false
    }

    // Arrows and methods installed directly on this retain the instance.
    pub(super) fn hides_instance_fields(&self, node: Node) -> bool {
        match node.kind() {
            "function_expression" => !node.parent().is_some_and(|assignment| {
                assignment.kind() == "assignment_expression"
                    && assignment
                        .child_by_field_name("left")
                        .and_then(|l| l.child_by_field_name("object"))
                        .is_some_and(|obj| obj.kind() == "this")
                    && self.assignment_owner(node).is_some()
            }),
            "function_declaration" | "generator_function" | "generator_function_declaration" => {
                true
            }
            "method_definition" if node.parent().is_some_and(|p| p.kind() == "object") => true,
            _ => Self::is_static_member(node),
        }
    }

    fn documented_type(&self, node: Node) -> Option<Target<'a>> {
        let (_, ty, _) = annotations(self.doc(node)?).find(|(tag, _, _)| *tag == "type")?;
        self.doc_type(ty)
    }

    fn documented_field(&mut self, node: Node, name: Node) {
        if name.kind() == "property_identifier"
            && let Some(ty) = self.documented_type(node)
        {
            self.fields.insert(self.text(name), ty);
        }
    }

    // Only inspect direct statements. A nested function may have a
    // different receiver, and conditional initializers may disagree.
    pub(super) fn constructor_fields(&mut self, body: Node, params: Node) {
        let mut locals = std::collections::HashSet::new();
        let mut hide = |n: Node| {
            locals.insert(self.text(n));
        };
        Self::binding_names(params, &mut hide);
        for stmt in body.named_children(&mut body.walk()) {
            if matches!(stmt.kind(), "function_declaration" | "class_declaration") {
                if let Some(name) = stmt.child_by_field_name("name") {
                    hide(name);
                }
            } else if matches!(stmt.kind(), "lexical_declaration" | "variable_declaration") {
                Self::binding_names(stmt, &mut hide);
            }
        }
        let mut inferred = std::collections::HashMap::new();
        for stmt in body.named_children(&mut body.walk()) {
            if stmt.kind() != "expression_statement" {
                continue;
            }
            let Some(expr) = stmt.named_child(0) else {
                continue;
            };
            match expr.kind() {
                "assignment_expression" => {
                    if let Some(left) = expr.child_by_field_name("left")
                        && left
                            .child_by_field_name("object")
                            .is_some_and(|n| n.kind() == "this")
                        && let Some(name) = left.child_by_field_name("property")
                    {
                        self.documented_field(stmt, name);
                        if name.kind() != "property_identifier" {
                            continue;
                        }
                        // A second write or an unsupported explicit annotation
                        // makes the initializer alone insufficient evidence.
                        let ty = expr
                            .child_by_field_name("right")
                            .filter(|v| v.kind() == "new_expression")
                            .and_then(|v| v.child_by_field_name("constructor"))
                            .filter(|c| c.kind() == "identifier" && !locals.contains(self.text(*c)))
                            .filter(|_| {
                                !self.doc(stmt).is_some_and(|doc| {
                                    annotations(doc).any(|(tag, _, _)| tag == "type")
                                })
                            })
                            .and_then(|c| self.binding(self.text(c)));
                        inferred
                            .entry(self.text(name))
                            .and_modify(|t| *t = None)
                            .or_insert(ty);
                    }
                }
                "call_expression"
                    if expr
                        .child_by_field_name("function")
                        .is_some_and(|n| self.text(n) == "Object.defineProperties") =>
                {
                    let Some(args) = expr.child_by_field_name("arguments") else {
                        continue;
                    };
                    let mut cursor = args.walk();
                    let mut args = args.named_children(&mut cursor).filter(|n| !n.is_extra());
                    if args.next().is_some_and(|a| a.kind() == "this")
                        && let Some(props) = args.next().filter(|a| a.kind() == "object")
                    {
                        for prop in props.named_children(&mut props.walk()) {
                            if let Some(name) = prop.child_by_field_name("key") {
                                self.documented_field(prop, name);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for (name, ty) in inferred {
            if let Some(ty) = ty {
                self.fields.entry(name).or_insert(ty);
            }
        }
    }

    pub(super) fn declared_field(&self, node: Node) -> Option<Target<'a>> {
        if self.js
            && let Some(ty) = self.documented_type(node)
        {
            return Some(ty);
        }
        self.declared(node)
    }

    pub(super) fn js_variable(&self, node: Node, name: Node) -> Option<Target<'a>> {
        if let Some(target) = self.documented_type(node) {
            return Some(target);
        }
        if let Some(value) = node.child_by_field_name("value") {
            if let Some(source) = self.required(value) {
                return Some(Target {
                    commonjs: true,
                    ..Target::new(source, "default")
                });
            }
            if value.kind() == "member_expression"
                && let Some(source) = self.required(value.child_by_field_name("object")?)
            {
                return Some(Target::new(
                    source,
                    self.text(value.child_by_field_name("property")?),
                ));
            }
            if matches!(
                value.kind(),
                "object" | "arrow_function" | "function_expression"
            ) || (value.kind() == "call_expression"
                && value
                    .child_by_field_name("function")
                    .is_some_and(|f| self.text(f) == "Object.create"))
            {
                return Some(Target::new("", self.text(name)));
            }
        }
        self.declared(node)
    }

    // Arrows inherit this. Stop at the nearest independent receiver, even
    // when the enclosing class is still visible to the visitor.
    fn constructor_owner(&self, assignment: Node) -> Option<Target<'a>> {
        let mut node = assignment.parent()?;
        loop {
            match node.kind() {
                "method_definition" => {
                    if node.parent()?.kind() != "class_body"
                        || self.text(node.child_by_field_name("name")?) != "constructor"
                        || node
                            .children(&mut node.walk())
                            .any(|c| c.kind() == "static")
                    {
                        return None;
                    }
                    return self.owner.clone();
                }
                "function_expression"
                | "function_declaration"
                | "generator_function"
                | "generator_function_declaration"
                | "class_body" => return None,
                _ => node = node.parent()?,
            }
        }
    }

    pub(super) fn assignment_owner(&self, node: Node) -> Option<Target<'a>> {
        let assignment = node
            .parent()
            .filter(|p| p.kind() == "assignment_expression")?;
        let left = assignment.child_by_field_name("left")?;
        let obj = left.child_by_field_name("object")?;
        if obj.kind() == "this" {
            if left.child_by_field_name("property")?.kind() != "property_identifier" {
                return None;
            }
            return self.constructor_owner(assignment);
        }
        let owner = self.text(obj);
        let owner = owner.strip_suffix(".prototype").unwrap_or(owner);
        (identifier(owner) && owner != "this" && owner != "exports").then(|| Target::new("", owner))
    }

    fn assignment(&mut self, node: Node) -> Result<()> {
        let (Some(left), Some(right)) = (
            node.child_by_field_name("left"),
            node.child_by_field_name("right"),
        ) else {
            return Ok(());
        };
        let lhs = self.text(left);
        if lhs == "module.exports" {
            if right.kind() == "object" {
                for item in right.named_children(&mut right.walk()) {
                    let key = item
                        .child_by_field_name("key")
                        .or_else(|| item.child_by_field_name("name"))
                        .unwrap_or(item);
                    let name = self.text(key);
                    if !identifier(name) {
                        continue;
                    }
                    let value = item.child_by_field_name("value").unwrap_or(item);
                    match value.kind() {
                        "identifier" | "shorthand_property_identifier" => {
                            if let Some(t) = self.binding(self.text(value))
                                && (t.name != name || !t.source.is_empty())
                            {
                                self.edges.push((name.into(), t, false));
                            }
                        }
                        "method_definition" | "function_expression" | "arrow_function" => {
                            self.record(key, Target::new("", name), false, true)?;
                        }
                        _ => {}
                    }
                }
            } else if right.kind() == "identifier" {
                self.edges
                    .push(("default".into(), Target::new("", self.text(right)), false));
            } else if let Some(path) = self.required(right) {
                self.edges.push(("*".into(), Target::new(path, "*"), false));
                self.edges
                    .push(("default".into(), Target::new(path, "default"), false));
            } else if matches!(
                right.kind(),
                "function_expression" | "arrow_function" | "class"
            ) {
                self.record(left, Target::new("", "default"), false, true)?;
            }
            return Ok(());
        }
        let (Some(obj), Some(prop)) = (
            left.child_by_field_name("object"),
            left.child_by_field_name("property"),
        ) else {
            return Ok(());
        };
        let base = self.text(obj);
        let name = self.text(prop);
        let export = matches!(base, "exports" | "module.exports");
        if export
            && right.kind() == "identifier"
            && let Some(t) = self.binding(self.text(right))
        {
            if name != t.name || !t.source.is_empty() {
                self.edges.push((name.into(), t, false));
            }
            return Ok(());
        }
        if !matches!(right.kind(), "function_expression" | "arrow_function") {
            return Ok(());
        }
        if export {
            self.record(prop, Target::new("", name), false, true)?;
        } else if let Some(owner) = self.assignment_owner(right) {
            self.record(prop, owner, true, true)?;
        }
        Ok(())
    }

    fn signature_key(&self, node: Node) -> Option<String> {
        let parent = node.parent()?;
        let name = |n: Node| n.child_by_field_name("name").map(|v| self.text(v));
        match parent.kind() {
            "variable_declarator" => Some(name(parent)?.into()),
            "assignment_expression" => {
                let left = parent.child_by_field_name("left")?;
                let prop = self.text(left.child_by_field_name("property")?);
                if matches!(
                    self.text(left.child_by_field_name("object")?),
                    "exports" | "module.exports"
                ) {
                    Some(prop.into())
                } else {
                    Some(self.assignment_owner(node)?.qualified(prop))
                }
            }
            "class_body" => Some(self.owner.as_ref()?.qualified(name(node)?)),
            "program" | "export_statement" => Some(name(node)?.into()),
            _ => None,
        }
    }

    pub(super) fn js_param(&self, node: Node, name: &str) -> Option<Target<'a>> {
        let (_, ty, _) =
            annotations(self.doc(node)?).find(|(tag, _, arg)| *tag == "param" && *arg == name)?;
        self.doc_type(ty)
    }

    pub(super) fn javascript(&mut self, node: Node) -> Result<()> {
        match node.kind() {
            "assignment_expression" => self.assignment(node)?,
            "catch_clause" => {
                if let Some(param) = node.child_by_field_name("parameter") {
                    self.shadow_constants(param);
                }
            }
            "variable_declarator" => {
                if let (Some(pattern), Some(value)) = (
                    node.child_by_field_name("name"),
                    node.child_by_field_name("value"),
                ) {
                    if pattern.kind() == "object_pattern" {
                        let path = self.required(value);
                        for entry in pattern.named_children(&mut pattern.walk()) {
                            let key = entry.child_by_field_name("key").unwrap_or(entry);
                            let alias = entry.child_by_field_name("value").unwrap_or(entry);
                            if identifier(self.text(key)) && identifier(self.text(alias)) {
                                self.bindings.push((
                                    self.text(alias),
                                    path.map(|p| Target::new(p, self.text(key))),
                                ));
                            }
                        }
                    } else if pattern.kind() == "identifier"
                        && matches!(value.kind(), "arrow_function" | "function_expression")
                    {
                        self.record(pattern, Target::new("", self.text(pattern)), false, true)?;
                    }
                }
            }
            "method_definition"
            | "function_declaration"
            | "function_expression"
            | "arrow_function" => {
                let doc = self.doc(node).unwrap_or("");
                if let Some(params) = node.child_by_field_name("parameters") {
                    for p in params.named_children(&mut params.walk()) {
                        let param = p.child_by_field_name("left").unwrap_or(p);
                        if param.kind() == "identifier" {
                            let name = self.text(param);
                            let ty = self
                                .js_param(node, name)
                                .or_else(|| self.callback_parameter(node, p));
                            self.bindings.push((name, ty));
                        } else {
                            self.shadow_constants(param);
                        }
                    }
                }
                if let Some((_, ty, _)) =
                    annotations(doc).find(|(tag, _, _)| matches!(*tag, "returns" | "return"))
                    && let Some(target) = self.doc_type(ty)
                    && let Some(key) = self.signature_key(node)
                {
                    self.metadata(
                        format!("R{key}"),
                        if ty == "this" {
                            "%this".into()
                        } else {
                            target.ty()
                        },
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn annotations(doc: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    doc.split('@').skip(1).filter_map(|part| {
        let (tag, rest) = part.split_once('{')?;
        let (ty, rest) = rest.split_once('}')?;
        let arg = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['[', ']']);
        Some((tag.trim(), ty.trim(), arg))
    })
}

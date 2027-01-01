//! Shared JavaScript and TypeScript bindings for declarations used before
//! their textual position in a module or class.
use super::{Node, Target, Visitor};
use std::collections::{HashMap, HashSet};

impl<'a> Visitor<'a> {
    // Arrows and methods installed directly on this retain the instance.
    pub(super) fn has_independent_receiver(&self, node: Node) -> bool {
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
            _ => false,
        }
    }

    // An object method has its own receiver. Only expose fields explicitly
    // forwarded by a simple getter such as get uri() { return that.uri; }.
    pub(super) fn forwarded_fields(&self, object: Node) -> HashMap<(bool, &'a str), Target<'a>> {
        let mut fields = HashMap::new();
        let Some(owner) = &self.owner else {
            return fields;
        };
        for getter in object.named_children(&mut object.walk()) {
            if getter.kind() != "method_definition"
                || !getter
                    .children(&mut getter.walk())
                    .any(|c| c.kind() == "get")
            {
                continue;
            }
            let value = getter
                .child_by_field_name("body")
                .filter(|body| body.named_child_count() == 1)
                .and_then(|body| body.named_child(0))
                .filter(|stmt| stmt.kind() == "return_statement")
                .and_then(|stmt| stmt.named_child(0))
                .filter(|v| v.kind() == "member_expression");
            if let Some(value) = value
                && let Some(alias) = value.child_by_field_name("object")
                && alias.kind() == "identifier"
                && let Some(receiver) = self.binding(self.text(alias))
                && receiver.name == owner.name
                && receiver.source == owner.source
                && receiver.steps.is_empty()
                && let Some(prop) = value.child_by_field_name("property")
                && let Some(ty) = self.fields.get(&(false, self.text(prop)))
                && let Some(name) = getter.child_by_field_name("name")
                && name.kind() == "property_identifier"
            {
                fields.insert((false, self.text(name)), ty.clone());
            }
        }
        fields
    }

    // Resolve constructors in module scope after imports and classes are
    // known. Keep these separate from bindings used during module execution.
    pub(super) fn collect_module_constants(&mut self, program: Node) {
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
                    && let Some(target) = if self.js {
                        self.js_variable(var, name)
                    } else {
                        self.declared(var)
                    }
                {
                    self.module_constants.insert(self.text(name), target);
                }
            }
        }
    }

    // Hide forward candidates even before a local declaration executes.
    // Visit binding positions only, not property keys or default values.
    pub(super) fn shadow_outer_bindings(&mut self, pattern: Node) {
        if self.module_constants.is_empty() && self.value_imports.is_empty() {
            return;
        }
        Self::binding_names(pattern, |n| {
            let name = self.text(n);
            if self.module_constants.contains_key(name) || self.value_imports.contains_key(name) {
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
                "required_parameter" | "optional_parameter" => pending.extend(
                    n.child_by_field_name("pattern")
                        .or_else(|| n.child_by_field_name("name")),
                ),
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

    // Only inspect direct statements. A nested function may have a
    // different receiver, and conditional initializers may disagree.
    pub(super) fn constructor_fields(&mut self, body: Node, params: Node) {
        let mut locals = HashSet::new();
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
        let mut inferred = HashMap::new();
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
                        if self.js {
                            self.documented_field(stmt, name);
                        }
                        if name.kind() != "property_identifier" {
                            continue;
                        }
                        // A second write or an unsupported explicit annotation
                        // makes the initializer alone insufficient evidence.
                        let ty = expr
                            .child_by_field_name("right")
                            .filter(|v| v.kind() == "new_expression")
                            .filter(|v| {
                                v.child_by_field_name("constructor").is_some_and(|c| {
                                    c.kind() == "identifier" && !locals.contains(self.text(c))
                                })
                            })
                            .filter(|_| !self.js || !self.has_type_doc(stmt))
                            .and_then(|v| self.infer(v));
                        inferred
                            .entry(self.text(name))
                            .and_modify(|t| *t = None)
                            .or_insert(ty);
                    }
                }
                "call_expression" if self.js => self.descriptor_fields(expr),
                _ => {}
            }
        }
        for (name, ty) in inferred {
            if let Some(ty) = ty {
                self.fields.entry((false, name)).or_insert(ty);
            }
        }
    }
}

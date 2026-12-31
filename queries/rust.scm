(call_expression function: (generic_function function: (identifier) @name)) @reference.call
(const_item name: (identifier) @name) @definition.constant
(static_item name: (identifier) @name) @definition.constant
; Limit bare value references to conventional constant names.
([
  (arguments (identifier) @name)
  (token_tree (identifier) @name)
  (binary_expression (identifier) @name)
  (let_declaration value: (identifier) @name)
  (return_expression (identifier) @name)
] @reference.constant
 (#match? @name "^[A-Z][A-Z0-9_]+$"))

; Match type positions without tagging declarations or type parameter binders.
(_type/type_identifier) @name @reference.type

; Rust paths can denote calls, function values, imports or constructors.
; Capture both ends, including nested paths such as crate::Recipe::make.
(scoped_identifier path: (identifier) @name) @reference.module
(scoped_identifier name: (identifier) @name) @reference.path
(scoped_type_identifier path: (identifier) @name) @reference.module
(scoped_use_list path: (identifier) @name) @reference.module
(use_list (identifier) @name) @reference.import
(use_as_clause path: (identifier) @name) @reference.import
(use_declaration argument: (identifier) @name) @reference.import
(generic_type type: (identifier) @name) @reference.type
(generic_type type: (type_identifier) @name) @reference.type
(scoped_type_identifier name: (type_identifier) @name) @reference.type
(struct_expression name: (type_identifier) @name) @reference.type
(struct_pattern type: (type_identifier) @name) @reference.type

; Macro arguments are token trees. Only infer paths and offset_of! types.
(token_tree (identifier) @name . "::") @reference.path
(token_tree "::" . (identifier) @name) @reference.path
((macro_invocation macro: (identifier) @reference.macro
   (token_tree . (identifier) @name @reference.type . ","))
 (#eq? @reference.macro "offset_of"))
((token_tree (identifier) @reference.macro . "!" . (token_tree . (identifier) @name @reference.type . ","))
 (#eq? @reference.macro "offset_of"))

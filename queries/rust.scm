(call_expression function: (scoped_identifier name: (identifier) @name)) @reference.call
(call_expression function: (generic_function function: (identifier) @name)) @reference.call
(const_item name: (identifier) @name) @definition.constant
(static_item name: (identifier) @name) @definition.constant
; Limit bare value references to conventional constant names.
([
  (arguments (identifier) @name)
  (token_tree (identifier) @name)
  (binary_expression (identifier) @name)
  (scoped_identifier name: (identifier) @name)
  (let_declaration value: (identifier) @name)
  (return_expression (identifier) @name)
] @reference.constant
 (#match? @name "^[A-Z][A-Z0-9_]+$"))

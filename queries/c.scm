; Capture declarations before the fallback identifier patterns.
(function_definition declarator: (_) @function)
(type_definition declarator: (_) @typedef)
(struct_specifier name: (type_identifier) @definition body: (_))
(union_specifier name: (type_identifier) @definition body: (_))
(enum_specifier name: (type_identifier) @definition body: (_))
(enumerator name: (identifier) @definition)
; Recovery nodes can split a macro body at a comment.
"#define" @macro
(parameter_declaration declarator: (_) @parameter)
(declaration declarator: (_) @declarator)
(field_declaration declarator: (_) @declarator)
(identifier) @value
(field_identifier) @member
(type_identifier) @type
(preproc_include path: (string_literal) @quoted_include)

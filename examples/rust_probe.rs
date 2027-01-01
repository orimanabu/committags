//! Emit syntactic reference candidates from Git cat-file --batch input.
use std::io::{self, BufRead, Read};
use tree_sitter::Node;
fn visit<'a>(n: Node<'_>, s: &'a str, mut owner: &'a str, mut params: &'a str) {
    let field = |k| n.child_by_field_name(k);
    let raw = |x: Node<'_>| &s[x.byte_range()];
    let get = |k| field(k).map(raw).unwrap_or("");
    let name = get("name");
    let emit = |k: &str, t: &str, m: &str, line: usize| println!("{k}\t{t}::{m}\t{line}");
    let line = n.start_position().row + 1;
    match n.kind() {
        "impl_item" => owner = get("type").split('<').next().unwrap(),
        "function_item" => {
            params = get("parameters");
            if n.parent()
                .and_then(|p| p.parent())
                .is_some_and(|p| p.kind() == "impl_item")
            {
                emit("def", owner, name, line);
                if matches!(get("return_type"), "Self") || get("return_type") == owner {
                    emit("returns", owner, name, line)
                }
            }
        }
        "call_expression" => {
            if let Some(f) = field("function") {
                if f.kind() == "scoped_identifier" {
                    if let Some((t, m)) = raw(f).rsplit_once("::") {
                        emit("static", t, m, line)
                    }
                }
                if f.kind() == "field_expression"
                    && let (Some(v), Some(m)) = (
                        f.child_by_field_name("value"),
                        f.child_by_field_name("field"),
                    )
                {
                    let l = m.start_position().row + 1;
                    if raw(v) == "self" {
                        emit("self", owner, raw(m), l)
                    }
                    if v.kind() == "identifier" {
                        for arg in params.trim_matches(['(', ')']).split(',') {
                            if let Some((a, t)) = arg.split_once(':')
                                && a.trim() == raw(v)
                            {
                                emit(
                                    "param",
                                    t.trim().trim_start_matches('&').trim_start_matches("mut "),
                                    raw(m),
                                    l,
                                )
                            }
                        }
                    }
                    if v.kind() == "call_expression"
                        && let Some(c) = v.child_by_field_name("function")
                        && c.kind() == "scoped_identifier"
                    {
                        emit("chain", raw(c), raw(m), l)
                    }
                }
            }
        }
        _ => {}
    }
    let mut cursor = n.walk();
    for child in n.named_children(&mut cursor) {
        visit(child, s, owner, params)
    }
}
fn main() -> io::Result<()> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let mut input = io::stdin().lock();
    loop {
        let mut header = String::new();
        if input.read_line(&mut header)? == 0 {
            break;
        }
        let mut data = vec![
            0;
            header
                .split_whitespace()
                .last()
                .unwrap()
                .parse::<usize>()
                .unwrap()
                + 1
        ];
        input.read_exact(&mut data)?;
        println!("@");
        if let Ok(s) = std::str::from_utf8(&data)
            && let Some(tree) = parser.parse(s, None)
        {
            visit(tree.root_node(), s, "", "")
        }
    }
    Ok(())
}

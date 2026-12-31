//! Shared operations on nested, positional type arguments.
// Type names contain type identifiers and nested argument lists.
// Split only at top-level commas, so Map<K,V> occupies one argument slot.
pub(crate) fn arguments(owner: &str) -> Vec<&str> {
    let Some((_, args)) = owner.strip_suffix('>').and_then(|s| s.split_once('<')) else {
        return vec![];
    };
    let mut depth = 0usize;
    args.split(|c| match c {
        '<' => {
            depth += 1;
            false
        }
        '>' => {
            depth = depth.saturating_sub(1);
            false
        }
        ',' => depth == 0,
        _ => false,
    })
    .collect()
}

// A substitution is simultaneous: a slot inside an actual argument belongs to
// its caller, never to the declaration being instantiated here.
pub(crate) fn instantiate(template: &str, args: &[&str]) -> String {
    substitute(template, args, None)
}

// Class and method slots live in separate scopes. Substitute them in a single
// pass so unresolved arguments from a caller cannot capture another slot.
pub(crate) fn substitute(template: &str, args: &[&str], method_args: Option<&[&str]>) -> String {
    if !template.contains('@') && (method_args.is_none() || !template.contains('^')) {
        return template.to_owned();
    }
    let mut out = String::new();
    let mut rest = template;
    while let Some(index) = rest.find(|c| c == '@' || (c == '^' && method_args.is_some())) {
        let (prefix, slot) = rest.split_at(index);
        let values = if slot.starts_with('^') {
            method_args.unwrap_or_default()
        } else {
            args
        };
        let tail = &slot[1..];
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        let arg = tail[..digits]
            .parse::<usize>()
            .ok()
            .and_then(|i| values.get(i))
            .copied()
            .unwrap_or("?");
        // Bound expansion for recursive declarations such as A<T> extends A<Pair<T,T>>.
        if out.len() + prefix.len() + arg.len() > 16384 {
            return "?".into();
        }
        out.push_str(prefix);
        out.push_str(arg);
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

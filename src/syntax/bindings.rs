//! Lexical lookup for visitors that append bindings and truncate on scope exit.

/// An unknown value (e.g. None) still hides earlier declarations.
pub(super) fn visible<'s, T>(stack: &'s [(&str, T)], name: &str) -> Option<&'s T> {
    stack
        .iter()
        .rev()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// Check a specific declaration without comparing inferred types. The caller
/// must keep its slot alive, as with module imports outside local scopes.
pub(super) fn visible_at<'s, T>(stack: &'s [(&str, T)], name: &str, slot: usize) -> Option<&'s T> {
    let (key, value) = stack.get(slot)?;
    (*key == name && visible(&stack[slot + 1..], name).is_none()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadowing_depends_on_declarations_not_inferred_values() {
        let mut stack = vec![("item", Some(1)), ("other", None)];
        assert_eq!(visible(&stack, "missing"), None);
        assert_eq!(visible_at(&stack, "item", 1), None);
        let mark = stack.len();
        stack.push(("item", Some(1)));
        assert_eq!(visible_at(&stack, "item", 0), None);
        stack.push(("item", None));
        assert_eq!(visible(&stack, "item"), Some(&None));
        assert_eq!(visible_at(&stack, "item", mark), None);
        stack.truncate(mark);
        assert_eq!(visible_at(&stack, "item", 0), Some(&Some(1)));
        assert_eq!(visible_at(&stack, "item", mark), None);
    }
}

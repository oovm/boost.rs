use compiler_optimize::*;

#[test]
fn parse_nested_application() {
    let term = parse_term("core.add(core.mul(2, 3), 4)").unwrap();
    assert!(matches!(term, Term::Apply { .. }));
}

#[test]
fn parse_literal_and_symbol() {
    assert_eq!(parse_term("42").unwrap(), Term::literal(42));
    assert_eq!(parse_term("graphic.dot").unwrap(), Term::symbol(qualified_from_dotted("graphic.dot")));
}

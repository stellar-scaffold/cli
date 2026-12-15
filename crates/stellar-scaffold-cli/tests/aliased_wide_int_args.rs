use stellar_scaffold_cli::config::schema::{Value, parse};

#[test]
fn aliased_wide_integer_args_keep_their_text() {
    let c = parse(
        "version: 2\ncontracts:\n  c:\n    args: { a: &n 170141183460469231731687303715884105727, b: *n }\n",
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    let args = &c.contracts.get("c").unwrap().args.as_ref().unwrap().value;
    assert_eq!(
        args.get("a").unwrap().value,
        Value::Int("170141183460469231731687303715884105727".into())
    );
    assert_eq!(
        args.get("b").unwrap().value,
        Value::Int("170141183460469231731687303715884105727".into())
    );
}

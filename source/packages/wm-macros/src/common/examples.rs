use super::{
  branch::{IfElse, Optional, Ordered, Unordered},
  error_handling::{ThenError, ToError, ToSpanError},
  named_parameter::NamedParameter,
  parenthesized::Parenthesized,
  peekable::{Peekable, TPeek},
};
use syn::{
  Ident, LitStr, Token,
  parse::{ParseStream, Parser},
};

#[test]
fn ordered_example() {
  type Pair = Ordered<(Ident, LitStr), Token![,]>;
  assert!(syn::parse_str::<Pair>(r#"name, "value""#).is_ok());
  assert!(syn::parse_str::<Pair>(r#""value", name"#).is_err());
}
#[test]
fn unordered_example() {
  type Pair = Unordered<(Ident, LitStr), Token![,]>;
  for input in [r#"name, "value""#, r#""value", name"#] {
    let parsed = syn::parse_str::<Pair>(input).unwrap();
    assert_eq!(parsed.items.0, "name");
    assert_eq!(parsed.items.1.value(), "value");
  }
  assert!(syn::parse_str::<Pair>("name, other_name").is_err());
}
#[test]
fn if_else_example() {
  type Choice = IfElse<Ident, LitStr>;
  assert!(syn::parse_str::<Choice>("name").is_ok_and(|x| x.is_if()));
  assert!(
    syn::parse_str::<Choice>(r#""value""#).is_ok_and(|x| x.is_else())
  );
}
#[test]
fn optional_example() {
  assert!(
    syn::parse_str::<Optional<Ident>>("name").is_ok_and(|x| x.is_some())
  );
  assert!(
    syn::parse_str::<Optional<Ident>>("").is_ok_and(|x| x.is_none())
  );
  let parse = |stream: ParseStream| -> syn::Result<_> {
    let optional = stream.parse::<Optional<Ident>>()?;
    let following = stream.parse::<LitStr>()?;
    Ok((optional, following))
  };
  let (optional, following) = parse.parse_str(r#""value""#).unwrap();
  assert!(optional.is_none());
  assert_eq!(following.value(), "value");
}
#[test]
fn ordered_optional_example() {
  type Pair = Ordered<(Ident, Optional<LitStr>), Token![,]>;
  assert!(
    syn::parse_str::<Pair>(r#"name, "value""#)
      .is_ok_and(|x| x.items.1.is_some())
  );
  assert!(
    syn::parse_str::<Pair>("name").is_ok_and(|x| x.items.1.is_none())
  );
  assert!(syn::parse_str::<Pair>("name, other_name").is_err());
}
#[test]
fn unordered_optional_example() {
  type Pair = Unordered<(Ident, Optional<LitStr>), Token![,]>;
  for input in [r#"name, "value""#, r#""value", name"#] {
    assert!(
      syn::parse_str::<Pair>(input).is_ok_and(|x| x.items.1.is_some())
    );
  }
  assert!(
    syn::parse_str::<Pair>("name").is_ok_and(|x| x.items.1.is_none())
  );
  assert!(syn::parse_str::<Pair>("name, other_name").is_err());
}
#[test]
fn then_error_example() {
  let result = "".is_empty().then_error("expected a non-empty string");
  assert_eq!(result.unwrap_err(), "expected a non-empty string");
  assert!(!false.then_error("error").unwrap());
}
#[test]
fn to_error_example() {
  let ident = syn::parse_str::<Ident>("name").unwrap();
  assert_eq!(
    ident.error("Unexpected identifier").to_string(),
    "Unexpected identifier"
  );
}
#[test]
fn to_span_error_example() {
  let parse = |stream: ParseStream| -> syn::Result<()> {
    Err(stream.span().serror("Expected token"))
  };
  assert_eq!(
    parse.parse_str("name").unwrap_err().to_string(),
    "Expected token"
  );
}
#[test]
fn named_parameter_example() {
  let parsed =
    syn::parse_str::<NamedParameter<Ident, LitStr>>(r#"name = "value""#)
      .unwrap();
  assert_eq!(parsed.name, "name");
  assert_eq!(parsed.param.value(), "value");
  assert!(
    syn::parse_str::<NamedParameter<Ident, LitStr>>("name").is_err()
  );
}
#[test]
fn parenthesized_example() {
  let parsed = syn::parse_str::<Parenthesized<Ident>>("(name)").unwrap();
  assert_eq!(parsed.0, "name");
  assert!(syn::parse_str::<Parenthesized<Ident>>("name").is_err());
}
#[test]
fn peekable_example() {
  let parse = |stream: ParseStream| -> syn::Result<Ident> {
    assert!(<Ident as Peekable>::peek(stream));
    stream.parse()
  };
  assert_eq!(parse.parse_str("name").unwrap(), "name");
}
#[test]
fn tpeek_example() {
  let parse = |stream: ParseStream| -> syn::Result<Ident> {
    assert!(stream.tpeek::<Ident>());
    assert!(!stream.tpeek::<LitStr>());
    stream.parse()
  };
  assert_eq!(parse.parse_str("name").unwrap(), "name");
}

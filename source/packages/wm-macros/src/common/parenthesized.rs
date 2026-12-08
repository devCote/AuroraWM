//! Type wrappers for parsing content that is within delimiters, such as
//! parenthesis or brackets.

/// Type wrapper for parsing content within parenthesis.
///
/// # Example
/// Parse a [syn::Ident] within parenthesis:
/// See the executable examples in the internal parser tests.
// Util type that will be used in future
#[allow(dead_code)]
pub struct Parenthesized<T>(pub T)
where
  T: syn::parse::Parse;

impl<T> syn::parse::Parse for Parenthesized<T>
where
  T: syn::parse::Parse,
{
  fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
    let content;
    syn::parenthesized!(content in input);
    Ok(Parenthesized(content.parse()?))
  }
}

impl<T> core::ops::Deref for Parenthesized<T>
where
  T: syn::parse::Parse,
{
  type Target = T;

  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

impl<T> core::ops::DerefMut for Parenthesized<T>
where
  T: syn::parse::Parse,
{
  fn deref_mut(&mut self) -> &mut Self::Target {
    &mut self.0
  }
}

use std::fmt;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// An API key value. Never printed, logged or serialized; only provider kinds read it with
/// [`Credential::expose`] when they build a request.
#[derive(Clone)]
pub struct Credential(String);

impl Credential {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Replaces every occurrence of the value in `text` with `[redacted]`.
    pub fn redact(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.0, REDACTED)
        }
    }

    /// Whether both values are equal, compared without leaking them through timing.
    pub fn same_value(&self, other: &Self) -> bool {
        let digest = |c: &Self| Sha256::digest(c.0.as_bytes());
        digest(self).ct_eq(&digest(other)).into()
    }
}

const REDACTED: &str = "[redacted]";

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Compile-time proof that `Credential` is not `Serialize`: the blanket impl makes
    // `NOT_SERIALIZE` ambiguous for any type that also implements `Serialize`.
    trait AmbiguousIfSerialize<A> {
        const NOT_SERIALIZE: () = ();
    }
    impl<T: ?Sized> AmbiguousIfSerialize<()> for T {}
    #[allow(dead_code)]
    struct IsSerialize;
    impl<T: ?Sized + serde::Serialize> AmbiguousIfSerialize<IsSerialize> for T {}
    const _: () = <Credential as AmbiguousIfSerialize<_>>::NOT_SERIALIZE;

    #[test]
    fn prints_redacted() {
        let key = Credential::new("AIzaSECRET");
        assert_eq!(
            format!("{key} {key:?} {:?}", Some(&key)),
            "[redacted] [redacted] Some([redacted])"
        );
    }

    #[test]
    fn redacts_every_occurrence() {
        let key = Credential::new("AIzaSECRET");
        assert_eq!(
            key.redact("key AIzaSECRET is invalid (AIzaSECRET)"),
            "key [redacted] is invalid ([redacted])"
        );
    }

    #[test]
    fn same_value_detection() {
        let paid = Credential::new("AIzaSame");
        assert!(paid.same_value(&Credential::new("AIzaSame")));
        assert!(!paid.same_value(&Credential::new("AIzaOther")));
    }
}

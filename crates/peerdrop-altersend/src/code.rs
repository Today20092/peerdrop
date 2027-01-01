use std::{fmt, str::FromStr};

/// An AlterSend join code. Treat its contents as a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Code(pub(crate) [u8; 32]);

/// The supplied text is not an AlterSend join code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCode;

impl fmt::Display for InvalidCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid AlterSend join code")
    }
}

impl std::error::Error for InvalidCode {}

impl FromStr for Code {
    type Err = InvalidCode;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(text, &mut bytes).map_err(|_| InvalidCode)?;
        Ok(Self(bytes))
    }
}

impl Code {
    /// Generate a fresh secret before sharing files.
    #[must_use]
    pub fn generate() -> Self {
        Self(rand::random())
    }

    /// Reveal the code for sharing with the other participant.
    #[must_use]
    pub fn expose(&self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code(…)")
    }
}

#[cfg(test)]
mod tests {
    use super::Code;

    #[test]
    fn code_is_checked_and_redacted() {
        let text = "12".repeat(32);
        let code: Code = text.parse().expect("valid code");
        assert_eq!(code.expose(), text);
        assert!(!format!("{code:?}").contains(&text));
        assert!("12".parse::<Code>().is_err());
        assert!("zz".repeat(32).parse::<Code>().is_err());
    }
}

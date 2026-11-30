//! Request header values are HTTP octets. Rust callers provide UTF-8 text
//! by default, while Web IDL ByteStrings map one code unit to one byte.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHeaderValue(Vec<u8>);

impl RequestHeaderValue {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn from_byte_string(value: &str) -> Option<Self> {
        if value.is_ascii() {
            return Some(Self::from(value));
        }
        value.chars().map(|ch| u8::try_from(u32::from(ch)).ok()).collect::<Option<Vec<_>>>().map(Self)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The Web IDL representation even when the wire value is valid UTF-8.
    pub fn to_byte_string(&self) -> String {
        if self.0.is_ascii() {
            return String::from_utf8_lossy(&self.0).into_owned();
        }
        self.0.iter().copied().map(char::from).collect()
    }
}

impl AsRef<[u8]> for RequestHeaderValue {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl From<String> for RequestHeaderValue {
    fn from(value: String) -> Self {
        Self(value.into_bytes())
    }
}

impl From<&str> for RequestHeaderValue {
    fn from(value: &str) -> Self {
        Self(value.as_bytes().to_vec())
    }
}

pub(crate) fn valid_wire_header(name: &str, value: &[u8]) -> bool {
    crate::mime::is_http_token(name) && !value.iter().any(|&byte| matches!(byte, 0 | b'\r' | b'\n'))
}

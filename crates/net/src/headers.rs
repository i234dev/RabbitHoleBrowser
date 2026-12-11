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
        byte_string(&self.0)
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

/// Reversible representation of an HTTP field value in a Rust string.
/// Each character is one octet, regardless of the octets' UTF-8 validity.
pub(crate) fn byte_string(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    bytes.iter().copied().map(char::from).collect()
}

/// Legacy text view for native consumers such as Location and Set-Cookie.
pub(crate) fn native_response_value(value: &str) -> std::borrow::Cow<'_, str> {
    if value.is_ascii() {
        return std::borrow::Cow::Borrowed(value);
    }
    let Some(octets) = RequestHeaderValue::from_byte_string(value) else {
        return std::borrow::Cow::Borrowed(value);
    };
    std::borrow::Cow::Owned(String::from_utf8_lossy(octets.as_bytes()).into_owned())
}

pub(crate) fn native_response_headers(mut headers: Vec<(String, String)>) -> Vec<(String, String)> {
    for (_, value) in &mut headers {
        if !value.is_ascii() {
            *value = native_response_value(value).into_owned();
        }
    }
    headers
}

//! Require a restricted AppContainer token with the LPAC opt-out.

use super::{checked, denied};
use std::io;
use std::mem::{size_of, size_of_val};
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::*, Security::*};

pub(super) fn verify(token: HANDLE) -> io::Result<()> {
    for class in [TokenHasRestrictions, TokenIsAppContainer, TokenIsLessPrivilegedAppContainer] {
        let mut value = 0u32;
        let mut bytes = 0;
        // SAFETY: all three flags fit in a DWORD. Zero the high bytes for a BOOLEAN reply.
        let result = checked(unsafe { GetTokenInformation(token, class, (&raw mut value).cast(), 4, &mut bytes) });
        require_flag(class, result.map(|_| (value, bytes)), || query_attribute(token))?;
    }
    Ok(())
}

fn require_flag(
    class: TOKEN_INFORMATION_CLASS,
    reply: io::Result<(u32, u32)>,
    fallback: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match reply {
        // TokenHasRestrictions may return a BOOLEAN instead of a DWORD.
        Ok((1, 4)) => Ok(()),
        Ok((1, 1)) if class == TokenHasRestrictions => Ok(()),
        Ok(_) => Err(denied()),
        // Some Windows 11 builds reject the LPAC class. Never override a negative reply.
        Err(err) if class == TokenIsLessPrivilegedAppContainer && err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => fallback(),
        Err(err) => Err(err),
    }
}

// TOKEN_SECURITY_ATTRIBUTE_V1 uses a counted UNICODE_STRING, unlike the
// similarly named CLAIM_SECURITY_ATTRIBUTE_V1. Only the UINT64 arm is read.
#[repr(C)]
struct TokenAttribute {
    name: UNICODE_STRING,
    kind: u16,
    reserved: u16,
    flags: u32,
    count: u32,
    values: *const u64,
}

#[repr(C)]
struct TokenAttributes {
    version: u16,
    reserved: u16,
    count: u32,
    entries: *const TokenAttribute,
}

const MAX_ATTRIBUTE_BYTES: usize = 64 * 1024;

fn query_attribute(token: HANDLE) -> io::Result<()> {
    let mut bytes = 0;
    // SAFETY: size query only. Bound the allocation and fail closed on races.
    let result = unsafe { GetTokenInformation(token, TokenSecurityAttributes, null_mut(), 0, &mut bytes) };
    if result != 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || !(size_of::<TokenAttributes>()..=MAX_ATTRIBUTE_BYTES).contains(&(bytes as usize))
    {
        return Err(denied());
    }
    let mut storage = vec![0u64; (bytes as usize).div_ceil(size_of::<u64>())];
    let mut actual = 0;
    // SAFETY: aligned, initialized storage large enough for the reported length.
    checked(unsafe { GetTokenInformation(token, TokenSecurityAttributes, storage.as_mut_ptr().cast(), bytes, &mut actual) })?;
    if actual != bytes {
        return Err(denied());
    }
    parse_attributes(&storage, actual as usize)
}

fn parse_attributes(storage: &[u64], bytes: usize) -> io::Result<()> {
    if bytes < size_of::<TokenAttributes>() || bytes > size_of_val(storage) {
        return Err(denied());
    }
    // Treat embedded pointers as addresses only. Derive every read from this
    // allocation and exclude the trailing padding in the last storage word.
    let base = storage.as_ptr().cast::<u8>();
    let region = |address: usize, len: usize| {
        let offset = address.checked_sub(base as usize).ok_or_else(denied)?;
        if offset.checked_add(len).is_none_or(|end| end > bytes) {
            return Err(denied());
        }
        Ok(base.wrapping_add(offset))
    };
    // SAFETY: the aligned header fits, and all fields are integers or raw pointers.
    let info = unsafe { &*base.cast::<TokenAttributes>() };
    if info.version != 1 || info.count == 0 || !info.entries.is_aligned() {
        return Err(denied());
    }
    let count = info.count as usize;
    let entries = region(info.entries as usize, count.checked_mul(size_of::<TokenAttribute>()).ok_or_else(denied)?)?;
    // SAFETY: the complete aligned array lies in storage. Its fields allow all bit patterns.
    let entries = unsafe { std::slice::from_raw_parts(entries.cast::<TokenAttribute>(), count) };
    let mut found = false;
    for item in entries {
        let name = &item.name;
        if name.Length == 0
            || name.Length % 2 != 0
            || name.MaximumLength % 2 != 0
            || name.Length > name.MaximumLength
            || !name.Buffer.is_aligned()
        {
            return Err(denied());
        }
        let start = region(name.Buffer as usize, name.MaximumLength as usize)?;
        // SAFETY: the checked capacity covers this aligned, counted UTF-16 string.
        let units = unsafe { std::slice::from_raw_parts(start.cast::<u16>(), name.Length as usize / 2) };
        if !units.iter().copied().eq("WIN://NOALLAPPPKG".encode_utf16()) {
            continue;
        }
        if found || item.kind != CLAIM_SECURITY_ATTRIBUTE_TYPE_UINT64 || item.flags != 0 || item.count != 1 {
            return Err(denied());
        }
        let value = region(item.values as usize, size_of::<u64>())?;
        // SAFETY: the complete UINT64 is in the buffer, possibly unaligned.
        if unsafe { value.cast::<u64>().read_unaligned() } != 1 {
            return Err(denied());
        }
        found = true;
    }
    if found {
        Ok(())
    } else {
        Err(denied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unexpected_fallback() -> io::Result<()> {
        panic!("unexpected LPAC attribute query");
    }

    #[test]
    fn only_restrictions_accepts_a_one_byte_flag() {
        for class in [TokenHasRestrictions, TokenIsAppContainer, TokenIsLessPrivilegedAppContainer] {
            require_flag(class, Ok((1, 4)), unexpected_fallback).unwrap();
            assert_eq!(require_flag(class, Ok((1, 1)), unexpected_fallback).is_ok(), class == TokenHasRestrictions);
            for reply in [(0, 1), (0, 4), (2, 1), (2, 4), (1, 0), (1, 2), (1, 3), (1, 5)] {
                assert!(require_flag(class, Ok(reply), unexpected_fallback).is_err());
            }
        }
    }

    #[test]
    fn only_an_unsupported_lpac_query_can_use_the_attribute() {
        let unsupported = || Err(io::Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32));
        for class in [TokenHasRestrictions, TokenIsAppContainer] {
            assert!(require_flag(class, unsupported(), unexpected_fallback).is_err());
        }
        let refused = Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32));
        assert!(require_flag(TokenIsLessPrivilegedAppContainer, refused, unexpected_fallback).is_err());
        require_flag(TokenIsLessPrivilegedAppContainer, unsupported(), || sample(192, |_| {})).unwrap();
        assert!(require_flag(TokenIsLessPrivilegedAppContainer, unsupported(), || sample(192, |s| s.value = 0)).is_err());
    }

    // Synthetic kernel output with absolute pointers into one 192-byte allocation.
    #[repr(C)]
    struct Sample {
        info: TokenAttributes,
        entries: [TokenAttribute; 2],
        name: [u16; 18],
        value: u64,
    }

    fn sample(bytes: usize, edit: impl FnOnce(&mut Sample)) -> io::Result<()> {
        let mut storage = [0u64; 24];
        assert!(size_of::<Sample>() <= size_of_val(&storage));
        // SAFETY: the aligned buffer fits Sample and all fields admit zero.
        // Set fields individually to preserve initialized padding in storage.
        let s = unsafe { &mut *storage.as_mut_ptr().cast::<Sample>() };
        s.info.version = 1;
        s.info.count = 1;
        s.info.entries = s.entries.as_ptr();
        s.value = 1;
        for (unit, ch) in s.name.iter_mut().zip("WIN://NOALLAPPPKG".encode_utf16()) {
            *unit = ch;
        }
        for item in &mut s.entries {
            item.name.Length = 34;
            item.name.MaximumLength = 36;
            item.name.Buffer = s.name.as_mut_ptr();
            item.kind = 2;
            item.count = 1;
            item.values = &raw const s.value;
        }
        edit(s);
        parse_attributes(&storage, bytes)
    }

    fn reject(edit: impl FnOnce(&mut Sample)) {
        assert_eq!(sample(192, edit).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn requires_one_exact_enabled_uint64_opt_out() {
        sample(192, |s| {
            s.info.count = 2;
            s.entries[0].name.Length -= 2;
            s.entries[1].name.MaximumLength = 34;
        })
        .unwrap();
        reject(|s| s.info.count = 2);
        reject(|s| s.name[0] = b'X' as u16);
        reject(|s| s.entries[0].name.Length = 36);
        reject(|s| s.entries[0].kind = 1);
        reject(|s| s.entries[0].flags = 1);
        reject(|s| s.entries[0].count = 0);
        reject(|s| s.entries[0].count = 2);
        reject(|s| s.value = 0);
        reject(|s| s.value = 2);
        reject(|s| s.value = (1 << 32) | 1);
    }

    #[test]
    fn rejects_truncated_or_malformed_attribute_lists() {
        for bytes in [size_of::<TokenAttributes>() - 1, size_of::<TokenAttributes>(), size_of::<Sample>() - 1, 193] {
            assert!(sample(bytes, |_| {}).is_err());
        }
        reject(|s| s.info.version = 2);
        reject(|s| s.info.count = 0);
        reject(|s| s.info.count = u32::MAX);
        reject(|s| s.info.entries = std::ptr::null());
        reject(|s| s.info.entries = s.info.entries.wrapping_byte_add(1));
        reject(|s| s.entries[0].name.Length = 33);
        reject(|s| s.entries[0].name.MaximumLength = 32);
        reject(|s| s.entries[0].name.MaximumLength = 35);
        reject(|s| s.entries[0].name.MaximumLength = u16::MAX - 1);
        reject(|s| s.entries[0].name.Buffer = s.name.as_mut_ptr().wrapping_byte_add(1));
        reject(|s| s.entries[0].name.Buffer = null_mut());
        reject(|s| s.entries[0].values = usize::MAX as *const u64);
        reject(|s| {
            s.info.count = 2;
            s.entries[1].name.Buffer = null_mut();
        });
    }
}

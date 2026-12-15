//! macOS Security.framework generic passwords. All calls run on a blocking
//! worker. No shell, command-line arguments, global environment or fallback file.
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use super::{MAX_SECRET_BYTES, Scope, Secret};
use anyhow::{Result, anyhow, ensure};
use sha2::{Digest, Sha256};

type Ref = *const c_void;
const UTF8: u32 = 0x0800_0100;
const NOT_FOUND: i32 = -25300;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: Ref;
    static kSecClassGenericPassword: Ref;
    static kSecAttrService: Ref;
    static kSecAttrAccount: Ref;
    static kSecValueData: Ref;
    static kSecReturnData: Ref;
    fn SecItemCopyMatching(query: Ref, result: *mut Ref) -> i32;
    fn SecItemUpdate(query: Ref, attributes: Ref) -> i32;
    fn SecItemAdd(attributes: Ref, result: *mut Ref) -> i32;
    fn SecItemDelete(query: Ref) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: Ref;
    // Opaque exported callback structs. Only their addresses are passed to CF.
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: Ref,
        value_callbacks: Ref,
    ) -> Ref;
    fn CFStringCreateWithBytes(
        allocator: Ref,
        bytes: *const u8,
        count: isize,
        encoding: u32,
        external: u8,
    ) -> Ref;
    fn CFDataCreate(allocator: Ref, bytes: *const u8, count: isize) -> Ref;
    fn CFGetTypeID(value: Ref) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(value: Ref) -> isize;
    fn CFDataGetBytePtr(value: Ref) -> *const u8;
    fn CFRelease(value: Ref);
}

/// Exactly one owned reference returned by a Create/Copy function.
struct Owned(Ref);

impl Owned {
    fn checked(raw: Ref) -> Result<Self> {
        ensure!(!raw.is_null(), "credential store returned no object");
        Ok(Self(raw))
    }

    fn string(value: &str) -> Result<Self> {
        // SAFETY: the UTF-8 slice stays live until CF has copied it.
        Self::checked(unsafe {
            CFStringCreateWithBytes(null(), value.as_ptr(), value.len() as isize, UTF8, 0)
        })
    }

    /// All keys and values must be valid CF objects. The standard CF callbacks
    /// retain them for the lifetime of this dictionary.
    unsafe fn dictionary<const N: usize>(keys: [Ref; N], values: [Ref; N]) -> Result<Self> {
        // SAFETY: arrays contain exactly N valid entries, and the callbacks
        // are the exported CoreFoundation CFType callback structures.
        Self::checked(unsafe {
            CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                N as isize,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            )
        })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: construction rejects null and ownership is never cloned.
        unsafe { CFRelease(self.0) };
    }
}

struct Identity {
    service: Owned,
    account: Owned,
}

impl Identity {
    fn new(scope: &Scope) -> Result<Self> {
        // Hash the full tuple, including the unmodified path bytes. Neither the
        // home path nor the actual credential belongs in account metadata.
        let home = std::path::absolute(&scope.home)?;
        let digest = Sha256::new()
            .chain_update(home.as_os_str().as_encoded_bytes())
            .chain_update([0])
            .chain_update(scope.service.as_bytes())
            .chain_update([0])
            .chain_update(scope.origin.as_bytes())
            .finalize();
        Ok(Self {
            service: Owned::string(&format!(
                "im.some.willdeep.credentials.v1.{}",
                scope.service
            ))?,
            account: Owned::string(&format!("{} / {digest:x}", scope.origin))?,
        })
    }

    fn selector(&self) -> Result<Owned> {
        // SAFETY: all constants are immortal and our two strings are live.
        unsafe {
            Owned::dictionary(
                [kSecClass, kSecAttrService, kSecAttrAccount],
                [kSecClassGenericPassword, self.service.0, self.account.0],
            )
        }
    }
}

fn check(status: i32) -> Result<()> {
    ensure!(
        status == 0,
        "credential store operation failed (OSStatus {status})"
    );
    Ok(())
}

pub(super) fn configured(scope: &Scope) -> Result<bool> {
    let query = Identity::new(scope)?.selector()?;
    // SAFETY: without a return-type key the API only checks for a match.
    match unsafe { SecItemCopyMatching(query.0, null_mut()) } {
        NOT_FOUND => Ok(false),
        status => check(status).map(|()| true),
    }
}

pub(super) fn lookup(scope: &Scope) -> Result<Option<Secret>> {
    let key = Identity::new(scope)?;
    // SAFETY: all dictionary entries are live and CopyMatching returns one
    // retained object for the first match when kSecReturnData is true.
    let result = unsafe {
        let query = Owned::dictionary(
            [kSecClass, kSecAttrService, kSecAttrAccount, kSecReturnData],
            [
                kSecClassGenericPassword,
                key.service.0,
                key.account.0,
                kCFBooleanTrue,
            ],
        )?;
        let mut raw = null();
        let status = SecItemCopyMatching(query.0, &mut raw);
        if status == NOT_FOUND {
            return Ok(None);
        }
        check(status)?;
        Owned::checked(raw)?
    };
    // SAFETY: type is checked before using CFData APIs. The result stays
    // alive and immutable until the credential is copied into its Rust owner.
    let bytes = unsafe {
        ensure!(
            CFGetTypeID(result.0) == CFDataGetTypeID(),
            "invalid credential item"
        );
        let length = CFDataGetLength(result.0);
        let ptr = CFDataGetBytePtr(result.0);
        ensure!(
            !ptr.is_null() && (1..=MAX_SECRET_BYTES as isize).contains(&length),
            "invalid credential item"
        );
        std::slice::from_raw_parts(ptr, length as usize)
    };
    let text = std::str::from_utf8(bytes).map_err(|_| anyhow!("invalid credential item"))?;
    Secret::new(text.to_owned()).map(Some)
}

pub(super) fn save(scope: &Scope, secret: &Secret) -> Result<()> {
    write(scope, secret, true)
}

pub(super) fn add(scope: &Scope, secret: &Secret) -> Result<()> {
    write(scope, secret, false)
}

fn write(scope: &Scope, secret: &Secret, replace: bool) -> Result<()> {
    let key = Identity::new(scope)?;
    let query = key.selector()?;
    let bytes = secret.expose().as_bytes();
    // SAFETY: CFDataCreate copies the borrowed bytes before returning. Even
    // if the OS retains the object it never holds a pointer to Rust memory.
    unsafe {
        let data = Owned::checked(CFDataCreate(null(), bytes.as_ptr(), bytes.len() as isize))?;
        let changes = Owned::dictionary([kSecValueData], [data.0])?;
        match if replace {
            SecItemUpdate(query.0, changes.0)
        } else {
            NOT_FOUND
        } {
            NOT_FOUND => {
                let attributes = Owned::dictionary(
                    [kSecClass, kSecAttrService, kSecAttrAccount, kSecValueData],
                    [
                        kSecClassGenericPassword,
                        key.service.0,
                        key.account.0,
                        data.0,
                    ],
                )?;
                check(SecItemAdd(attributes.0, null_mut()))
            }
            status => check(status),
        }
    }
}

pub(super) fn delete(scope: &Scope) -> Result<()> {
    let query = Identity::new(scope)?.selector()?;
    // SAFETY: query always restricts class, namespaced service and account.
    match unsafe { SecItemDelete(query.0) } {
        NOT_FOUND => Ok(()),
        status => check(status),
    }
}

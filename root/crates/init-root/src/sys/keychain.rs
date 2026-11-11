//! The macOS keychain for the `keychain` store (keys/mod.rs; providers v2 §3.4.2, as built in PV-06): Security.framework's
//! file-keychain calls, in process, so an item's ACL is the default for an item a process creates: init-root alone
//! reads it without a prompt (not `/usr/bin/security`, which the design's tool route would have trusted, and with it
//! any same-user process that can run it). The calls name the default keychain (`SecKeychainCopyDefault`) and never a
//! path: `security add-generic-password` with a keychain path that does not exist writes into the login keychain
//! instead (seen 2026-11-02, docs/root/egress.md §3.2). User interaction is off, so a call that would raise a dialog
//! (a locked keychain, or a Root binary the item's ACL does not name, such as an ad-hoc-signed upgrade) fails at once
//! instead of blocking the daemon on it. The framework is opened with `dlopen` only when the store is used, so a Root
//! on `file` loads none of it. Service `dev.init.root`; the account is the store's `<kind>/<provider>`.
use std::ffi::{CStr, c_void};
use std::io;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

type Status = i32;
type Ref = *const c_void;
/// `errSecItemNotFound`, `errSecDuplicateItem`.
const NOT_FOUND: Status = -25300;
const DUPLICATE: Status = -25299;
const SERVICE: &[u8] = b"dev.init.root";

/// The Security.framework functions this backend calls (SecKeychain.h, SecKeychainItem.h; CFRelease).
type Interaction = unsafe extern "C" fn(u8) -> Status;
type CopyDefault = unsafe extern "C" fn(*mut Ref) -> Status;
type Find = unsafe extern "C" fn(Ref, u32, *const u8, u32, *const u8, *mut u32, *mut *mut c_void, *mut Ref) -> Status;
type Add = unsafe extern "C" fn(Ref, u32, *const u8, u32, *const u8, u32, *const c_void, *mut Ref) -> Status;
type Modify = unsafe extern "C" fn(Ref, *const c_void, u32, *const c_void) -> Status;
type Delete = unsafe extern "C" fn(Ref) -> Status;
type Free = unsafe extern "C" fn(*mut c_void, *mut c_void) -> Status;
type Release = unsafe extern "C" fn(Ref);

struct Fns {
    interaction: Interaction,
    default: CopyDefault,
    find: Find,
    add: Add,
    modify: Modify,
    delete: Delete,
    free: Free,
    release: Release,
}

fn fns() -> io::Result<&'static Fns> {
    static F: OnceLock<Option<Fns>> = OnceLock::new();
    let f = F.get_or_init(|| {
        // SAFETY: dlopen of a system framework by its absolute path, and dlsym of NUL-terminated names; each symbol is
        // transmuted to the C signature its header declares.
        unsafe {
            let h = libc::dlopen(c"/System/Library/Frameworks/Security.framework/Security".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if h.is_null() {
                return None;
            }
            let s = |n: &CStr| Some(libc::dlsym(h, n.as_ptr())).filter(|p| !p.is_null());
            Some(Fns {
                interaction: std::mem::transmute::<*mut c_void, Interaction>(s(c"SecKeychainSetUserInteractionAllowed")?),
                default: std::mem::transmute::<*mut c_void, CopyDefault>(s(c"SecKeychainCopyDefault")?),
                find: std::mem::transmute::<*mut c_void, Find>(s(c"SecKeychainFindGenericPassword")?),
                add: std::mem::transmute::<*mut c_void, Add>(s(c"SecKeychainAddGenericPassword")?),
                modify: std::mem::transmute::<*mut c_void, Modify>(s(c"SecKeychainItemModifyAttributesAndData")?),
                delete: std::mem::transmute::<*mut c_void, Delete>(s(c"SecKeychainItemDelete")?),
                free: std::mem::transmute::<*mut c_void, Free>(s(c"SecKeychainItemFreeContent")?),
                release: std::mem::transmute::<*mut c_void, Release>(s(c"CFRelease")?),
            })
        }
    });
    f.as_ref().ok_or_else(|| io::Error::other("Security.framework is not available"))
}

fn ok(s: Status) -> io::Result<()> {
    if s == 0 { Ok(()) } else { Err(io::Error::other(format!("keychain status {s}"))) }
}

/// A Core Foundation reference this backend owns, released on drop.
struct Owned(&'static Fns, Ref);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.1.is_null() {
            // SAFETY: a reference returned to us with +1 retain by a Copy/Find call.
            unsafe { (self.0.release)(self.1) };
        }
    }
}

fn open() -> io::Result<Owned> {
    let f = fns()?;
    let mut kc = null();
    // SAFETY: plain C calls with a valid out-pointer.
    ok(unsafe { (f.interaction)(0) })?;
    ok(unsafe { (f.default)(&mut kc) })?;
    Ok(Owned(f, kc))
}

/// The item, and with `data` its value, copied out; the framework's copy is zeroed and freed.
fn find_item(kc: &Owned, account: &str, data: bool) -> io::Result<Option<(Owned, Option<Vec<u8>>)>> {
    let f = kc.0;
    let (mut len, mut pd, mut item) = (0u32, null_mut::<c_void>(), null());
    let (lp, dp) = if data { (&mut len as *mut u32, &mut pd as *mut *mut c_void) } else { (null_mut(), null_mut()) };
    // SAFETY: the service and account buffers outlive the call; the out-pointers are valid or NULL as allowed.
    let s = unsafe { (f.find)(kc.1, SERVICE.len() as u32, SERVICE.as_ptr(), account.len() as u32, account.as_ptr(), lp, dp, &mut item) };
    if s == NOT_FOUND {
        return Ok(None);
    }
    ok(s)?;
    let item = Owned(f, item);
    let value = (!pd.is_null()).then(|| {
        // SAFETY: on success `pd` points to `len` bytes the framework allocated for us until FreeContent.
        let b = unsafe { std::slice::from_raw_parts_mut(pd.cast::<u8>(), len as usize) };
        let v = b.to_vec();
        super::zero(b);
        // SAFETY: `pd` came from this Find call and is freed once.
        unsafe { (f.free)(null_mut(), pd) };
        v
    });
    Ok(Some((item, value)))
}

/// The value of `account` in the default keychain; the caller zeroes it.
pub fn find(account: &str) -> io::Result<Option<Vec<u8>>> {
    Ok(find_item(&open()?, account, true)?.and_then(|(_, v)| v))
}

/// Adds `account` = `data` to the default keychain, or replaces its value.
pub fn put(account: &str, data: &[u8]) -> io::Result<()> {
    let kc = open()?;
    let (d, n) = (data.as_ptr().cast::<c_void>(), data.len() as u32);
    // SAFETY: every buffer outlives the call; no item reference is asked for.
    let r = unsafe { (kc.0.add)(kc.1, SERVICE.len() as u32, SERVICE.as_ptr(), account.len() as u32, account.as_ptr(), n, d, null_mut()) };
    if r != DUPLICATE {
        return ok(r);
    }
    let (it, _) = find_item(&kc, account, false)?.ok_or_else(|| io::Error::other("the keychain item went away"))?;
    // SAFETY: `it` is a live item reference; no attributes change, only the data.
    ok(unsafe { (kc.0.modify)(it.1, null(), n, d) })
}

/// Deletes `account` from the default keychain; false when it was not there.
pub fn delete(account: &str) -> io::Result<bool> {
    let kc = open()?;
    match find_item(&kc, account, false)? {
        None => Ok(false),
        // SAFETY: `it` is a live item reference.
        Some((it, _)) => ok(unsafe { (kc.0.delete)(it.1) }).map(|()| true),
    }
}

#[cfg(test)]
mod tests {
    /// The framework and every symbol resolve (`dlopen` and `dlsym` only: no keychain is opened or read).
    #[test]
    fn security_framework_symbols_resolve() {
        assert!(super::fns().is_ok());
    }
}

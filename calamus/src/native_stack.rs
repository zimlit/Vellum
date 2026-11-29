//! The machine stack's limit for compiled code.
//!
//! Compiled code compares `rsp` with [`limit`] at every function entry,
//! so deep recursion signals `excessive-lisp-nesting` instead of running
//! off the end of the thread's stack. The limit is the bottom of the
//! current thread's stack (stacks grow down) plus a reserve for the
//! primitives and runtime code the deepest Lisp calls.
//!
//! Primitives that call functions can recurse without entering compiled
//! code (`apply` applying `apply`), so `Ctx::funcall` compares the stack
//! [`pointer()`] with the limit too.
//!
//! No standard API gives a thread's stack bounds, so each OS has its own
//! [`bounds`]. Elsewhere there's no limit.

/// Stack kept free below the limit (at most a quarter of the stack).
const RESERVE: usize = 256 << 10;

/// The lowest address compiled code lets this thread's stack reach; 0,
/// which turns the check off, if the bounds can't be found.
pub(crate) fn limit() -> usize {
    match bounds() {
        Some((bottom, size)) => bottom + RESERVE.min(size / 4),
        None => 0,
    }
}

/// The machine stack pointer.
#[inline(always)]
pub(crate) fn pointer() -> usize {
    let sp: usize;
    // SAFETY: only reads the register.
    unsafe {
        std::arch::asm!(
            "mov {}, rsp",
            out(reg) sp,
            options(nomem, nostack, preserves_flags),
        );
    }
    sp
}

/// The current thread's stack: its lowest address and its size.
#[cfg(target_os = "linux")]
fn bounds() -> Option<(usize, usize)> {
    use std::ffi::c_void;

    /// `pthread_attr_t`: 56 bytes on x86-64, in glibc and musl alike.
    #[repr(C)]
    struct PthreadAttr([u64; 7]);

    unsafe extern "C" {
        fn pthread_self() -> usize;
        fn pthread_getattr_np(thread: usize, attr: *mut PthreadAttr) -> i32;
        fn pthread_attr_getstack(
            attr: *const PthreadAttr,
            addr: *mut *mut c_void,
            size: *mut usize,
        ) -> i32;
        fn pthread_attr_destroy(attr: *mut PthreadAttr) -> i32;
    }

    let mut attr = PthreadAttr([0; 7]);
    let (mut bottom, mut size) = (std::ptr::null_mut(), 0);
    // SAFETY: `pthread_getattr_np` initializes `attr`, which is destroyed
    // after use.
    unsafe {
        if pthread_getattr_np(pthread_self(), &mut attr) != 0 {
            return None;
        }
        let ok = pthread_attr_getstack(&attr, &mut bottom, &mut size) == 0;
        pthread_attr_destroy(&mut attr);
        ok.then_some((bottom as usize, size))
    }
}

#[cfg(target_os = "freebsd")]
fn bounds() -> Option<(usize, usize)> {
    use std::ffi::c_void;

    /// `pthread_attr_t` is a pointer to an opaque struct.
    type PthreadAttr = *mut c_void;

    unsafe extern "C" {
        fn pthread_self() -> usize;
        fn pthread_attr_init(attr: *mut PthreadAttr) -> i32;
        fn pthread_attr_get_np(thread: usize, attr: *mut PthreadAttr) -> i32;
        fn pthread_attr_getstack(
            attr: *const PthreadAttr,
            addr: *mut *mut c_void,
            size: *mut usize,
        ) -> i32;
        fn pthread_attr_destroy(attr: *mut PthreadAttr) -> i32;
    }

    let mut attr: PthreadAttr = std::ptr::null_mut();
    let (mut bottom, mut size) = (std::ptr::null_mut(), 0);
    // SAFETY: `attr` is initialized before use and destroyed after.
    unsafe {
        if pthread_attr_init(&mut attr) != 0 {
            return None;
        }
        let ok = pthread_attr_get_np(pthread_self(), &mut attr) == 0
            && pthread_attr_getstack(&attr, &mut bottom, &mut size) == 0;
        pthread_attr_destroy(&mut attr);
        ok.then_some((bottom as usize, size))
    }
}

#[cfg(target_os = "macos")]
fn bounds() -> Option<(usize, usize)> {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn pthread_self() -> usize;
        /// The top of the stack (its highest address).
        fn pthread_get_stackaddr_np(thread: usize) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: usize) -> usize;
    }

    // SAFETY: plain queries about the calling thread.
    let (top, size) = unsafe {
        let thread = pthread_self();
        (
            pthread_get_stackaddr_np(thread) as usize,
            pthread_get_stacksize_np(thread),
        )
    };
    Some((top.checked_sub(size)?, size))
}

#[cfg(windows)]
fn bounds() -> Option<(usize, usize)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }

    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the calling thread's limits to the two words. The
    // low limit is the bottom of the reserved stack; guard pages commit
    // it as it grows, which compiled code's small frames never skip.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    Some((low, high.checked_sub(low)?))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "macos",
    windows
)))]
fn bounds() -> Option<(usize, usize)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_is_below_this_frame() {
        let (sp, limit) = (pointer(), limit());
        assert!(limit > 0, "found this thread's stack");
        assert!(limit < sp, "{limit:#x} below {sp:#x}");
    }
}

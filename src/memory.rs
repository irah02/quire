//! Gives freed memory back to the system.

/// Call after freeing much at once. On Linux, glibc otherwise keeps what large pictures
/// took, and Quire goes on looking as big as it once was. Other systems do this themselves.
pub fn give_back() {
    // Not on the window's thread: it can take a few milliseconds.
    #[cfg(all(target_os = "linux", target_env = "gnu", not(test)))]
    std::thread::spawn(|| {
        // SAFETY: it may be called at any time, from any thread. It only returns what
        // nothing uses any more.
        unsafe { libc::malloc_trim(0) };
    });
}

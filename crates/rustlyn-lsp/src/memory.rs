//! What the allocator keeps after a compilation.

/// Gives the memory nothing is in any more back to the system.
///
/// A compilation is made on every core and mostly let go at the next one.
/// glibc keeps what a thread freed for that thread, in an arena of its own,
/// and hands back only what is at the end of it: a server that compiled for
/// an hour held half as much again as its project needs. Other allocators do
/// this by themselves.
pub fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: it takes the locks it needs, and may be called at any time.
        unsafe { malloc_trim(0) };
    }
}

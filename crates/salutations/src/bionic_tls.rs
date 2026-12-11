//! Keeps the window's thread-locals off the TLS slots of Android's bionic.
//!
//! On aarch64 glibc puts the executable's static TLS block right after the
//! 16-byte TCB, at tp+16. On phones that reach their GPU through libhybris,
//! the Android GL driver (Mali's libGLES) writes bionic's slots tp+16..tp+63
//! (`TLS_SLOT_APP` .. `TLS_SLOT_ART_THREAD_SELF`, e.g. the current GL context
//! in `TLS_SLOT_OPENGL`) with inline code. The first thread-locals of the
//! window then share memory with them: the Unified Inbox rows of the
//! preferences got the driver's pointers as their vector, and opening an
//! account's settings crashed. An alignment of 64 makes both the linker and
//! glibc start the block at tp+64, past bionic's last slot, as Android's own
//! linker demands of arm64 executables.

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
#[repr(align(64))]
struct BionicTlsGap(#[allow(dead_code)] u8);

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
thread_local! {
    static BIONIC_TLS_GAP: BionicTlsGap = const { BionicTlsGap(0) };
}

/// Referenced from `main` so the link keeps the variable, and with it the
/// alignment of the whole block.
pub fn reserve() {
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    BIONIC_TLS_GAP.with(|gap| {
        std::hint::black_box(std::ptr::from_ref(gap));
    });
}

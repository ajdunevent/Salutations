//! Starts the window's TLS block at tp+64 on aarch64: Android GL drivers
//! loaded through libhybris write bionic's slots at tp+16..tp+63.

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
#[repr(align(64))]
struct BionicTlsGap(#[allow(dead_code)] u8);

#[cfg(all(target_arch = "aarch64", target_os = "linux"))]
thread_local! {
    static BIONIC_TLS_GAP: BionicTlsGap = const { BionicTlsGap(0) };
}

/// Must be called from `main`, or the link drops the variable and its
/// alignment.
pub fn reserve() {
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    BIONIC_TLS_GAP.with(|gap| {
        std::hint::black_box(std::ptr::from_ref(gap));
    });
}

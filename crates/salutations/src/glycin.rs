//! Image decoding with glycin, whose loaders run in a sandbox of their
//! own, so an attachment is never parsed in this process.

use std::time::Duration;

use gtk::gdk;
use gtk::glib::{self, prelude::*, translate::*};

#[link(name = "glycin-2")]
unsafe extern "C" {
    fn gly_loader_new_for_bytes(bytes: *mut glib::ffi::GBytes) -> *mut glib::gobject_ffi::GObject;
    fn gly_loader_load(loader: *mut glib::gobject_ffi::GObject, error: *mut *mut glib::ffi::GError) -> *mut glib::gobject_ffi::GObject;
    fn gly_image_next_frame(image: *mut glib::gobject_ffi::GObject, error: *mut *mut glib::ffi::GError) -> *mut glib::gobject_ffi::GObject;
    fn gly_image_get_width(image: *mut glib::gobject_ffi::GObject) -> u32;
    fn gly_image_get_height(image: *mut glib::gobject_ffi::GObject) -> u32;
    fn gly_frame_get_delay(frame: *mut glib::gobject_ffi::GObject) -> i64;
}

#[link(name = "glycin-gtk4-2")]
unsafe extern "C" {
    fn gly_gtk_frame_get_texture(frame: *mut glib::gobject_ffi::GObject) -> *mut gdk::ffi::GdkTexture;
}

/// A decoded image; its frames are read one after another.
pub struct Image(glib::Object);

// The loader process is reached over D-Bus; one thread uses an image at a time.
unsafe impl Send for Image {}

pub struct Frame {
    pub texture: gdk::Texture,
    /// Until the next frame; None for a still image.
    pub delay: Option<Duration>,
}

// GdkTexture is immutable once made.
pub struct SendFrame(pub Frame);
unsafe impl Send for SendFrame {}

impl Image {
    /// Blocks while the loader starts and reads the image.
    pub fn load(bytes: &glib::Bytes) -> Result<Image, glib::Error> {
        unsafe {
            let loader: glib::Object = from_glib_full(gly_loader_new_for_bytes(bytes.to_glib_none().0));
            let mut error = std::ptr::null_mut();
            let image = gly_loader_load(loader.as_ptr(), &mut error);
            if !error.is_null() {
                return Err(from_glib_full(error));
            }
            Ok(Image(from_glib_full(image)))
        }
    }

    pub fn size(&self) -> (u32, u32) {
        unsafe { (gly_image_get_width(self.0.as_ptr()), gly_image_get_height(self.0.as_ptr())) }
    }

    /// Blocks; after an animation's last frame the first comes again.
    pub fn next_frame(&self) -> Result<SendFrame, glib::Error> {
        unsafe {
            let mut error = std::ptr::null_mut();
            let frame = gly_image_next_frame(self.0.as_ptr(), &mut error);
            if !error.is_null() {
                return Err(from_glib_full(error));
            }
            let frame: glib::Object = from_glib_full(frame);
            let texture: gdk::Texture = from_glib_full(gly_gtk_frame_get_texture(frame.as_ptr()));
            let delay = gly_frame_get_delay(frame.as_ptr());
            let delay = (delay > 0).then(|| Duration::from_micros(delay as u64));
            Ok(SendFrame(Frame { texture, delay }))
        }
    }
}

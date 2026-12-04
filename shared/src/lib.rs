//! # shared — window + Metal layer + event loop boilerplate
//!
//! Every sample in `LearnMetalRust/` reuses this crate so the per-sample
//! `main.rs` can focus on the Metal concept being introduced (clearing,
//! drawing a triangle, argument buffers, animation, etc.) instead of
//! duplicating ~150 lines of AppKit + CAMetalLayer setup each time.
//!
//! ## What `shared` provides
//!
//! * [`App`] — owns an `NSApplication`, an `NSWindow`, a `CAMetalLayer`
//!   swapchain, a `MTLDevice`, and a `MTLCommandQueue`.
//! * [`App::run`] — pumps the AppKit event loop by hand and calls your
//!   closure once per frame with a [`Frame`] that exposes the device,
//!   queue, current drawable, and dimensions.
//! * [`Frame`] — per-frame context handed to your render closure.
//!
//! ## Usage
//!
//! ```no_run
//! use shared::App;
//!
//! fn main() {
//!     let app = App::new("00 - Window", 800.0, 600.0);
//!     app.run(|frame| {
//!         // Build a render pass that clears to red, then commit.
//!         // (See any sample's main.rs for the full pattern.)
//!     });
//! }
//! ```
//!
//! ## Platform
//!
//! macOS only — depends on AppKit, QuartzCore, Metal, and the Objective-C
//! runtime. `cargo check --target aarch64-apple-darwin` works on any host;
//! running requires a Mac.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(non_snake_case, non_camel_case_types, non_upper_case_globals)]
#![allow(clippy::missing_safety_doc, clippy::new_without_default)]

use std::ffi::CStr;
use std::time::Instant;

// Re-export the whole metal-cpp-rs prelude so samples can pull commonly used
// types (`MTLClearColor`, `MTLRenderPassDescriptor`, `NSString`, ...) from
// `shared` without naming every module of the dependency.
pub use metal_cpp_rs::prelude::*;
// The raw msg-send helpers are not part of the crate's prelude; the AppKit
// wrappers below use them directly. (`Class`, `Obj`, `Ref`, `Strong`,
// `autoreleasepool`, `CAMetalLayer`, `CAMetalDrawable`, `CGSize`, ... already
// come through the glob above.)
use metal_cpp_rs::objc_abi::{
    NSUInteger, ObjBOOL, Raw, bool_arg, send, send_bool, send_stret, send1, send4,
};

// ---------------------------------------------------------------------------
// AppKit constants
// ---------------------------------------------------------------------------

/// NSApplicationActivationPolicyRegular
const ACTIVATION_POLICY_REGULAR: i64 = 0;

/// NSWindowStyleMask bits.
const WINDOW_STYLE_TITLED: u64 = 1;
const WINDOW_STYLE_CLOSABLE: u64 = 2;
const WINDOW_STYLE_MINIATURIZABLE: u64 = 4;
const WINDOW_STYLE_RESIZABLE: u64 = 8;
const WINDOW_STYLE_DEFAULT: u64 = WINDOW_STYLE_TITLED
    | WINDOW_STYLE_CLOSABLE
    | WINDOW_STYLE_MINIATURIZABLE
    | WINDOW_STYLE_RESIZABLE;

/// NSBackingStoreBuffered
const WINDOW_BACKING_BUFFERED: u64 = 2;

/// HID key code for Escape.
pub const KEY_ESC: u16 = 53;

// ---------------------------------------------------------------------------
// Force-link the frameworks this crate talks to. Referencing a class symbol
// is the only stable anchor; it makes the linker emit `LC_LOAD_DYLIB` for
// AppKit (QuartzCore and Metal are anchored the same way inside
// `metal-cpp-rs` itself).
// ---------------------------------------------------------------------------

#[cfg_attr(target_vendor = "apple", link(name = "AppKit", kind = "framework"))]
unsafe extern "C" {
    #[link_name = "OBJC_CLASS_$_NSApplication"]
    static _NS_APPLICATION_CLASS: u8;
}

/// Keeps the `OBJC_CLASS_$_NSApplication` reference alive. Returns the
/// (opaque) address of the class symbol.
#[doc(hidden)]
pub fn appkit_force_link() -> usize {
    std::ptr::addr_of!(_NS_APPLICATION_CLASS) as usize
}

// ---------------------------------------------------------------------------
// AppKit wrappers (minimal — just what `App` needs).
//
// `metal-cpp-rs` wraps Metal and Foundation but not AppKit, so the classes
// below are declared by hand against the crate's raw ABI, exactly like the
// crate's own examples do. Each wrapper struct is a `#[repr(transparent)]`
// newtype over an `id` implementing `Obj`.
// ---------------------------------------------------------------------------

/// Registers an Objective-C selector from a NUL-terminated string literal
/// (the crate's `sel!` macro is `pub(crate)`, so the pattern is replicated
/// here against the public ABI; selectors are interned by the runtime).
fn ns_sel(name: &'static CStr) -> Sel {
    unsafe { Sel::from_cstr(name) }
}

/// A rectangle (matches NSRect / CGRect layout).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct NSRect {
    pub origin: NSPoint,
    pub size: CGSize,
}

/// A 2D point (matches NSPoint / CGPoint layout).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct NSPoint {
    pub x: f64,
    pub y: f64,
}

/// Declares a typed wrapper over an Objective-C class — a hand-rolled copy
/// of the crate's `objc_class!` macro (which is `pub(crate)`).
macro_rules! appkit_class {
    ($(#[$m:meta])* $name:ident : $cls:literal;) => {
        $(#[$m])*
        #[repr(transparent)]
        #[derive(Clone, Copy)]
        pub struct $name(Raw);

        impl Obj for $name {
            fn from_raw(ptr: Raw) -> Self {
                $name(ptr)
            }
            fn as_raw(&self) -> Raw {
                self.0
            }
            unsafe fn class_ptr() -> Class {
                Class::from_cstr(CStr::from_bytes_with_nul(concat!($cls, "\0").as_bytes()).unwrap())
            }
        }

        impl $name {
            /// `+[Cls alloc]` — owning (+1), uninitialized object.
            #[allow(dead_code)]
            pub unsafe fn alloc() -> Strong<Self> {
                Strong::from_transfer(metal_cpp_rs::objc_abi::alloc_raw(Self::class_ptr()))
            }
            /// The Objective-C `Class` object.
            #[allow(dead_code)]
            pub fn class() -> Class {
                unsafe { Self::class_ptr() }
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}({:p})", stringify!($name), self.0)
            }
        }
    };
}

appkit_class!(
    /// `NSApplication` — the shared app object and its event loop plumbing.
    NSApplication : "NSApplication";
);

impl NSApplication {
    /// `+[NSApplication sharedApplication]` (autoreleased +0 → retained).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn sharedApplication() -> Strong<NSApplication> {
        Strong::from_retain(send::<Raw>(
            NSApplication::class_ptr().ptr(),
            ns_sel(c"sharedApplication"),
        ))
    }

    /// `-[NSApplication setActivationPolicy:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn setActivationPolicy(&self, policy: i64) {
        send1::<i64, ()>(self.as_raw(), ns_sel(c"setActivationPolicy:"), policy);
    }

    /// `-[NSApplication finishLaunching]` — completes AppKit start-up.
    /// `App::run` pumps the event loop by hand instead of calling
    /// `-[NSApplication run]`, so this must be sent explicitly before any
    /// activation request, or windows never become key.
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn finishLaunching(&self) {
        send::<()>(self.as_raw(), ns_sel(c"finishLaunching"));
    }

    /// `-[NSApplication activateIgnoringOtherApps:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn activateIgnoringOtherApps(&self, flag: bool) {
        send1::<ObjBOOL, ()>(
            self.as_raw(),
            ns_sel(c"activateIgnoringOtherApps:"),
            bool_arg(flag),
        );
    }

    /// `-[NSApplication nextEventMatchingMask:untilDate:inMode:dequeue:]`
    /// (autoreleased +0 → retained; nil when nothing pending).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn nextEventMatchingMask_untilDate_inMode_dequeue(
        &self,
        mask: NSUInteger,
        until: Raw,
        mode: Raw,
        dequeue: bool,
    ) -> Strong<NSEvent> {
        let ev = send4::<NSUInteger, Raw, Raw, ObjBOOL, Raw>(
            self.as_raw(),
            ns_sel(c"nextEventMatchingMask:untilDate:inMode:dequeue:"),
            mask,
            until,
            mode,
            bool_arg(dequeue),
        );
        Strong::from_retain(ev)
    }

    /// `-[NSApplication sendEvent:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn sendEvent(&self, event: Ref<NSEvent>) {
        send1::<Raw, ()>(self.as_raw(), ns_sel(c"sendEvent:"), event.as_raw());
    }

    /// `-[NSApplication terminate:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn terminate(&self, sender: Raw) {
        send1::<Raw, ()>(self.as_raw(), ns_sel(c"terminate:"), sender);
    }
}

appkit_class!(
    /// `NSWindow` — a titled, closable, resizable window.
    NSWindow : "NSWindow";
);

impl NSWindow {
    /// `-initWithContentRect:styleMask:backing:defer:` — consumes the
    /// alloc's +1 and returns the initialized window.
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn init_with_content_rect(
        window: Strong<NSWindow>,
        content_rect: NSRect,
        style: NSUInteger,
        backing: NSUInteger,
        defer: bool,
    ) -> Strong<NSWindow> {
        let raw = window.into_raw();
        let initialized = send4::<NSRect, NSUInteger, NSUInteger, ObjBOOL, Raw>(
            raw,
            ns_sel(c"initWithContentRect:styleMask:backing:defer:"),
            content_rect,
            style,
            backing,
            bool_arg(defer),
        );
        Strong::from_transfer(initialized)
    }

    /// `-[NSWindow setTitle:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn setTitle(&self, title: Ref<NSString>) {
        send1::<Raw, ()>(self.as_raw(), ns_sel(c"setTitle:"), title.as_raw());
    }

    /// `-[NSWindow setReleasedWhenClosed:]` — programmatic windows default
    /// to `YES`, which would let AppKit drop a reference it does not hold
    /// once the window closes; turn it off so the owning `Strong` stays
    /// the single owner.
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn setReleasedWhenClosed(&self, flag: bool) {
        send1::<ObjBOOL, ()>(
            self.as_raw(),
            ns_sel(c"setReleasedWhenClosed:"),
            bool_arg(flag),
        );
    }

    /// `-[NSWindow makeKeyAndOrderFront:]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn makeKeyAndOrderFront(&self, sender: Raw) {
        send1::<Raw, ()>(self.as_raw(), ns_sel(c"makeKeyAndOrderFront:"), sender);
    }

    /// `-[NSWindow contentView]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn contentView(&self) -> Ref<NSView> {
        Ref::from_raw(send::<Raw>(self.as_raw(), ns_sel(c"contentView")))
    }

    /// `-[NSWindow backingScaleFactor]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn backingScaleFactor(&self) -> f64 {
        send::<f64>(self.as_raw(), ns_sel(c"backingScaleFactor"))
    }

    /// `-[NSWindow isVisible]` (BOOL-returning getter, arch-aware).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn isVisible(&self) -> bool {
        send_bool(self.as_raw(), ns_sel(c"isVisible"))
    }

    /// `-[NSWindow isMiniaturized]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn isMiniaturized(&self) -> bool {
        send_bool(self.as_raw(), ns_sel(c"isMiniaturized"))
    }
}

appkit_class!(
    /// `NSView` — the window's content view (made layer-hosting for Metal).
    NSView : "NSView";
);

impl NSView {
    /// `-[NSView setLayer:]` (layer-hosting: assign the layer first).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn setLayer(&self, layer: Raw) {
        send1::<Raw, ()>(self.as_raw(), ns_sel(c"setLayer:"), layer);
    }

    /// `-[NSView setWantsLayer:]` (then turn on layer backing).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn setWantsLayer(&self, flag: bool) {
        send1::<ObjBOOL, ()>(self.as_raw(), ns_sel(c"setWantsLayer:"), bool_arg(flag));
    }

    /// `-[NSView bounds]` (32-byte struct — `objc_msgSend_stret` on x86_64).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn bounds(&self) -> NSRect {
        send_stret::<NSRect>(self.as_raw(), ns_sel(c"bounds"))
    }
}

appkit_class!(
    /// `NSEvent` — event objects pulled off the application queue.
    NSEvent : "NSEvent";
);

impl NSEvent {
    /// `-[NSEvent type]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn eventType(&self) -> NSUInteger {
        send::<NSUInteger>(self.as_raw(), ns_sel(c"type"))
    }

    /// `-[NSEvent keyCode]`
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn keyCode(&self) -> u16 {
        send::<u16>(self.as_raw(), ns_sel(c"keyCode"))
    }
}

appkit_class!(
    /// `NSDate` — used only to pace the manual event loop.
    NSDate : "NSDate";
);

impl NSDate {
    /// `+[NSDate distantPast]` (autoreleased +0 → retained).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn distantPast() -> Strong<NSDate> {
        Strong::from_retain(send::<Raw>(
            NSDate::class_ptr().ptr(),
            ns_sel(c"distantPast"),
        ))
    }

    /// `+[NSDate dateWithTimeIntervalSinceNow:]` (autoreleased +0 → retained).
    ///
    /// # Safety
    /// Calls into the Objective-C runtime.
    pub unsafe fn dateWithTimeIntervalSinceNow(seconds: f64) -> Strong<NSDate> {
        Strong::from_retain(send1::<f64, Raw>(
            NSDate::class_ptr().ptr(),
            ns_sel(c"dateWithTimeIntervalSinceNow:"),
            seconds,
        ))
    }
}

/// `-contentsScale` on a `CALayer` (`CAMetalLayer` inherits it) — keep the
/// layer's backing resolution in sync with the display scale.
///
/// # Safety
/// Calls into the Objective-C runtime.
unsafe fn set_layer_contents_scale(layer: Raw, scale: f64) {
    send1::<f64, ()>(layer, ns_sel(c"setContentsScale:"), scale);
}

/// NSEvent type constants (subset).
const EVENT_KEY_DOWN: u64 = 10;

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Per-frame context handed to the render closure.
pub struct Frame {
    /// The Metal device.
    pub device: Ref<MTLDevice>,
    /// The command queue (call `.commandBuffer()` to get a fresh buffer).
    pub queue: Ref<MTLCommandQueue>,
    /// The current drawable to render into. Get its texture via
    /// `drawable.texture()`.
    pub drawable: Ref<CAMetalDrawable>,
    /// Drawable width in pixels (already multiplied by backing scale).
    pub width: u32,
    /// Drawable height in pixels.
    pub height: u32,
    /// Seconds since the app started — useful for animation.
    pub time: f32,
    /// Seconds since the previous frame (clamped to 0.1).
    pub dt: f32,
}

/// A macOS window with a Metal layer attached.
pub struct App {
    device: Strong<MTLDevice>,
    queue: Strong<MTLCommandQueue>,
    layer: Strong<CAMetalLayer>,
    window: Strong<NSWindow>,
    ns_app: Strong<NSApplication>,
    started: Instant,
    last_frame: Instant,
    running: bool,
}

impl App {
    /// Create a window titled `title` with a `width`×`height` point content
    /// area and a `CAMetalLayer` swapchain attached.
    ///
    /// # Panics
    /// Panics if no Metal device is available or AppKit fails to initialize
    /// (i.e. not running on macOS).
    pub fn new(title: &str, width: f64, height: f64) -> App {
        // Load AppKit (and let metal-cpp-rs anchor QuartzCore + Metal) before
        // any Objective-C class lookup.
        appkit_force_link();
        metal_cpp_rs::quartz_core::quartz_core_force_link();

        unsafe {
            let device = MTLCreateSystemDefaultDevice();
            if device.is_nil() {
                panic!("MTLCreateSystemDefaultDevice() returned nil — Metal is unavailable");
            }
            let queue = device.newCommandQueue();
            if queue.is_nil() {
                panic!("newCommandQueue() returned nil");
            }

            // NSApplication
            let ns_app = NSApplication::sharedApplication();
            ns_app.setActivationPolicy(ACTIVATION_POLICY_REGULAR);
            // The event loop below is pumped by hand, so the start-up half of
            // AppKit has to be driven explicitly: until `finishLaunching` has
            // run, the window never becomes key and no keyboard input arrives.
            ns_app.finishLaunching();

            // CAMetalLayer
            let layer = CAMetalLayer::layer();
            layer.setDevice(device.as_ref());
            layer.setPixelFormat(MTLPixelFormat::PixelFormatBGRA8Unorm);
            layer.setFramebufferOnly(true);
            layer.setMaximumDrawableCount(3);

            // NSWindow
            let win_alloc = NSWindow::alloc();
            let rect = NSRect {
                origin: NSPoint { x: 0.0, y: 0.0 },
                size: CGSize::Make(width, height),
            };
            let window = NSWindow::init_with_content_rect(
                win_alloc,
                rect,
                WINDOW_STYLE_DEFAULT,
                WINDOW_BACKING_BUFFERED,
                false,
            );
            // The `Strong` owns the single +1 of alloc/init; a programmatically
            // created window defaults to `releasedWhenClosed = YES`, which
            // would make AppKit release a reference it does not own.
            window.setReleasedWhenClosed(false);
            window.setTitle(NSString::from_str(title).as_ref());

            // Layer-hosting view: assign the layer first, then turn on layer
            // backing (the order AppKit documents).
            let content = window.contentView();
            content.setLayer(layer.as_ref().as_raw());
            content.setWantsLayer(true);

            let bounds = content.bounds();
            let scale = window.backingScaleFactor().max(1.0);
            set_layer_contents_scale(layer.as_ref().as_raw(), scale);
            layer.setDrawableSize(CGSize::Make(
                bounds.size.width * scale,
                bounds.size.height * scale,
            ));

            ns_app.activateIgnoringOtherApps(true);
            window.makeKeyAndOrderFront(std::ptr::null_mut());

            App {
                device,
                queue,
                layer,
                window,
                ns_app,
                started: Instant::now(),
                last_frame: Instant::now(),
                running: true,
            }
        }
    }

    /// The Metal device backing this app.
    pub fn device(&self) -> &Strong<MTLDevice> {
        &self.device
    }

    /// Run the event loop until ESC or the close button ends it. Calls `f`
    /// once per frame with a fresh [`Frame`].
    pub fn run<F: FnMut(&Frame)>(mut self, mut f: F) {
        while self.running {
            autoreleasepool(|| unsafe {
                self.pump_events();
                if !self.running {
                    return;
                }
                self.sync_size();
                // The owning drawable reference must outlive the frame
                // callback: `nextDrawable` hands back a +1 (`Strong`), and
                // releasing it before the render pass presents the drawable
                // would tear the swapchain image out from under the GPU.
                let drawable = self.layer.nextDrawable();
                if drawable.is_nil() {
                    return;
                }
                let now = Instant::now();
                let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
                self.last_frame = now;
                let (w, h) = self.drawable_size();
                let frame = Frame {
                    device: self.device.as_ref(),
                    queue: self.queue.as_ref(),
                    drawable: drawable.as_ref(),
                    width: w,
                    height: h,
                    time: self.started.elapsed().as_secs_f32(),
                    dt,
                };
                f(&frame);
            });
        }
        unsafe { self.ns_app.terminate(std::ptr::null_mut()) };
    }

    unsafe fn pump_events(&mut self) {
        let mode_ns = NSString::from_str("kCFRunLoopDefaultMode");
        // Block briefly for the next event, then drain everything pending.
        let mut until = NSDate::dateWithTimeIntervalSinceNow(1.0 / 120.0);
        loop {
            let event = self.ns_app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSUInteger::MAX,
                until.as_ref().as_raw(),
                mode_ns.as_ref().as_raw(),
                true,
            );
            if event.is_nil() {
                break;
            }
            if event.eventType() == EVENT_KEY_DOWN && event.keyCode() == KEY_ESC {
                self.running = false;
                break;
            }
            self.ns_app.sendEvent(event.as_ref());
            until = NSDate::distantPast();
        }
        if self.running {
            // Stop when the window is closed (not when merely miniaturized).
            self.running = self.window.isVisible() || self.window.isMiniaturized();
        }
    }

    unsafe fn sync_size(&mut self) {
        let content = self.window.contentView();
        let bounds = content.bounds();
        let scale = self.window.backingScaleFactor().max(1.0);
        self.layer.setDrawableSize(CGSize::Make(
            bounds.size.width * scale,
            bounds.size.height * scale,
        ));
    }

    unsafe fn drawable_size(&self) -> (u32, u32) {
        let size = self.layer.drawableSize();
        ((size.width as u32).max(1), (size.height as u32).max(1))
    }
}

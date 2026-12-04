//! # 10 — Frame Debugging: Capture GPU Commands for Debugging
//!
//! Uses `MTLCaptureManager` to capture a single frame's GPU commands into
//! a `.gputrace` file that you can open in Xcode's GPU debugger. Capturing
//! one frame is enough to inspect every draw call, shader, and resource.
//!
//! The sample renders a spinning triangle (reusing sample 03's animation)
//! and captures the first ~60 frames to `./frame_debugging.gputrace`.
//!
//! Run with: `cargo run -p frame_debugging`
//!
//! After running, open the trace in Xcode:
//! ```sh
//! open frame_debugging.gputrace
//! ```

#![allow(unsafe_op_in_unsafe_fn)]
use metal_cpp_rs::prelude::*;
use shared::{
    App, Frame, MTLClearColor, MTLCompileOptions, MTLLoadAction, MTLPixelFormat, MTLPrimitiveType,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLResourceOptions, MTLStoreAction,
};

const SHADER_SOURCE: &str = r#"
#include <metal_stdlib>
using namespace metal;
struct VertexIn { float2 position; float4 color; };
struct VertexOut { float4 position [[position]]; float4 color; };
struct Args { float rotation; };
vertex VertexOut vs(device const VertexIn* v [[buffer(0)]],
                    constant Args& args [[buffer(1)]],
                    uint vid [[vertex_id]]) {
    float2 p = v[vid].position;
    float c = cos(args.rotation), s = sin(args.rotation);
    VertexOut o;
    o.position = float4(p.x*c - p.y*s, p.x*s + p.y*c, 0.0, 1.0);
    o.color = v[vid].color;
    return o;
}
fragment float4 fs(VertexOut i [[stage_in]]) { return i.color; }
"#;

#[repr(C)]
#[derive(Copy, Clone)]
struct Vertex {
    position: [f32; 2],
    color: [f32; 4],
}

const VERTICES: [Vertex; 3] = [
    Vertex {
        position: [-0.5, -0.5],
        color: [1.0, 0.2, 0.2, 1.0],
    },
    Vertex {
        position: [0.5, -0.5],
        color: [0.2, 1.0, 0.2, 1.0],
    },
    Vertex {
        position: [0.0, 0.5],
        color: [0.2, 0.2, 1.0, 1.0],
    },
];

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Args {
    rotation: f32,
}

fn main() {
    let app = App::new("10 - Frame Debugging", 800.0, 600.0);
    let device = app.device().as_ref();
    let pipeline = unsafe { build_pipeline(device, SHADER_SOURCE, "vs", "fs") };
    let vb = unsafe { upload(device, &VERTICES) };
    let ub = unsafe { device.newBuffer(4, MTLResourceOptions::ResourceStorageModeShared) };

    // --- Set up MTLCaptureManager ---
    // Capture the first 60 frames to a file, then stop.
    let mut frames_captured: u32 = 0;
    let mut capture_stopped = !unsafe { capture_started(device) };
    if !capture_stopped {
        println!("GPU capture started → will write to ./frame_debugging.gputrace");
    }

    app.run(|frame: &Frame| unsafe {
        let args = Args {
            rotation: frame.time,
        };
        *(ub.contents() as *mut Args) = args;

        let tex = frame.drawable.texture();
        let rp = MTLRenderPassDescriptor::renderPassDescriptor();
        let ca = rp.colorAttachments().objectAtIndexedSubscript(0);
        ca.as_attachment().setTexture(tex);
        ca.as_attachment()
            .setLoadAction(MTLLoadAction::LoadActionClear);
        ca.as_attachment()
            .setStoreAction(MTLStoreAction::StoreActionStore);
        ca.setClearColor(MTLClearColor::Make(0.05, 0.05, 0.08, 1.0));

        let cb = frame.queue.commandBuffer();
        let enc = cb.renderCommandEncoder(rp.as_ref());
        enc.setRenderPipelineState(pipeline.as_ref());
        enc.setVertexBuffer(vb.as_ref(), 0, 0);
        enc.setVertexBuffer(ub.as_ref(), 0, 1);
        enc.drawPrimitives(MTLPrimitiveType::PrimitiveTypeTriangle, 0, 3);
        enc.endEncoding();

        cb.presentDrawable(frame.drawable.as_raw());
        cb.commit();
        cb.waitUntilCompleted();

        frames_captured += 1;
        if !capture_stopped && frames_captured >= 60 {
            println!("Captured 60 frames. Stopping capture.");
            stop_capture();
            capture_stopped = true;
            println!("Open the trace in Xcode: open frame_debugging.gputrace");
        }
    });
}

/// Start a GPU capture for the default device, writing 60 frames to
/// `frame_debugging.gputrace`.
///
/// Uses the typed `MTLCaptureManager` / `MTLCaptureDescriptor` wrappers:
/// `MTLCaptureDestination::CaptureDestinationGPUTraceDocument` (= 2) makes
/// the capture land in an `.gputrace` document that Xcode can open.
unsafe fn capture_started(device: Ref<MTLDevice>) -> bool {
    let mgr = MTLCaptureManager::sharedCaptureManager();
    if !mgr.supportsDestination(MTLCaptureDestination::CaptureDestinationGPUTraceDocument) {
        eprintln!("GPU trace document capture is not supported on this machine");
        return false;
    }

    let path = NSString::from_str("frame_debugging.gputrace");
    let url = NSURL::fileURLWithPath(&path);

    let desc = MTLCaptureDescriptor::new();
    // Capture everything the device submits (the sample's command queue
    // hangs off this device).
    desc.setCaptureObject(device.as_raw());
    desc.setDestination(MTLCaptureDestination::CaptureDestinationGPUTraceDocument);
    desc.setOutputURL(url.as_ref());

    let mut error = Strong::<NSError>::nil();
    let ok = mgr.startCapture(desc.as_ref(), &mut error);
    if !ok {
        eprintln!(
            "Capture start failed: {}",
            if error.is_nil() {
                "(unknown)".to_string()
            } else {
                error.localizedDescription().to_string()
            }
        );
        return false;
    }
    true
}

/// Stop the active GPU capture.
unsafe fn stop_capture() {
    MTLCaptureManager::sharedCaptureManager().stopCapture();
}

unsafe fn build_pipeline(
    device: Ref<MTLDevice>,
    src: &str,
    vs: &str,
    fs: &str,
) -> Strong<MTLRenderPipelineState> {
    let library = device.newLibrary(
        NSString::from_str(src).as_ref(),
        MTLCompileOptions::new().as_ref(),
        &mut Strong::<NSError>::nil(),
    );
    let desc = MTLRenderPipelineDescriptor::new();
    desc.setVertexFunction(
        library
            .newFunction(NSString::from_str(vs).as_ref())
            .as_ref(),
    );
    desc.setFragmentFunction(
        library
            .newFunction(NSString::from_str(fs).as_ref())
            .as_ref(),
    );
    desc.colorAttachments()
        .objectAtIndexedSubscript(0)
        .setPixelFormat(MTLPixelFormat::PixelFormatBGRA8Unorm);
    device.newRenderPipelineState(desc.as_ref(), &mut Strong::<NSError>::nil())
}

unsafe fn upload<T: Copy>(device: Ref<MTLDevice>, data: &[T]) -> Strong<MTLBuffer> {
    let buf = device.newBuffer(
        std::mem::size_of_val(data) as u64,
        MTLResourceOptions::ResourceStorageModeShared,
    );
    std::ptr::copy_nonoverlapping(data.as_ptr(), buf.contents() as *mut T, data.len());
    buf
}

//! The GL functions virglrenderer names that WebGL2 (Emscripten's GL layer) does not have: those wasm-ld finds
//! undefined when virglrenderer 1.3.0 is linked with Emscripten 7.0.1 (prototypes from the Khronos headers it ships),
//! but for the core functions under other names (`epoxy/gl.h` maps those). The renderer reaches them only through
//! features the context does not report (GLES 3.1 and 3.2, desktop GL, extensions WebGL lacks), so a call is a
//! mismatch between the reported caps and the renderer: each says so once, and does nothing. Made again when either
//! version changes.
//!
//! Each is declared by its parameters' types as wasm has them (what the linker checks against the C prototype):
//! `Ptr` for any pointer, GL's integer and float types by their sizes.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};

use tm_gpu_rt::log;

type Ptr = *const c_void;

/// The first call of `name`: said once.
fn missing(name: &str, said: &AtomicBool) {
    if !said.swap(true, Ordering::Relaxed) {
        log(
            &alloc::format!("virgl: {name} is not in WebGL2: the call did nothing"),
            true,
        );
    }
}

extern crate alloc;

macro_rules! missing {
    ($($name:ident($($ty:ty),*);)*) => {
        $(
            #[unsafe(no_mangle)]
            pub extern "C" fn $name($(_: $ty),*) {
                static SAID: AtomicBool = AtomicBool::new(false);
                missing(stringify!($name), &SAID);
            }
        )*
    };
}

missing! {
    glActiveShaderProgram(u32, u32);
    glAlphaFunc(u32, f32);
    glBeginConditionalRender(u32, u32);
    glBeginConditionalRenderNV(u32, u32);
    glBeginQueryIndexed(u32, u32, u32);
    glBindFragDataLocationIndexed(u32, u32, u32, Ptr);
    glBindFragDataLocationIndexedEXT(u32, u32, u32, Ptr);
    glBindImageTexture(u32, u32, i32, u8, i32, u32, u32);
    glBindProgramPipeline(u32);
    glBindVertexBuffer(u32, u32, isize, i32);
    glBindVertexBuffers(u32, i32, Ptr, Ptr, Ptr);
    glBlendBarrierKHR();
    glBlendEquationSeparateiARB(u32, u32, u32);
    glBlendFuncSeparateiARB(u32, u32, u32, u32, u32);
    glBufferStorage(u32, isize, Ptr, u32);
    glClampColor(u32, u32);
    glClearTexSubImage(u32, i32, i32, i32, i32, i32, i32, i32, u32, u32, Ptr);
    glClearTexSubImageEXT(u32, i32, i32, i32, i32, i32, i32, i32, u32, u32, Ptr);
    glClipControl(u32, u32);
    glClipPlane(u32, Ptr);
    glColorMaskIndexedEXT(u32, u8, u8, u8, u8);
    glCompressedTexSubImage1D(u32, i32, i32, i32, u32, i32, Ptr);
    glCopyImageSubData(u32, u32, i32, i32, i32, i32, u32, u32, i32, i32, i32, i32, i32, i32, i32);
    glCreateMemoryObjectsEXT(i32, Ptr);
    glDebugMessageCallback(Ptr, Ptr);
    glDebugMessageInsert(u32, u32, u32, u32, i32, Ptr);
    glDeleteMemoryObjectsEXT(i32, Ptr);
    glDeleteProgramPipelines(i32, Ptr);
    glDepthRangeIndexed(u32, f64, f64);
    glDepthRangeIndexedfOES(u32, f32, f32);
    glDisableClientState(u32);
    glDisableIndexedEXT(u32, u32);
    glDispatchCompute(u32, u32, u32);
    glDispatchComputeIndirect(isize);
    glDrawArraysIndirect(u32, Ptr);
    glDrawElementsBaseVertex(u32, i32, u32, Ptr, i32);
    glDrawElementsIndirect(u32, u32, Ptr);
    glDrawElementsInstancedBaseInstance(u32, i32, u32, Ptr, i32, u32);
    glDrawElementsInstancedBaseVertex(u32, i32, u32, Ptr, i32, i32);
    glDrawElementsInstancedBaseVertexBaseInstance(u32, i32, u32, Ptr, i32, i32, u32);
    glDrawPixels(i32, i32, u32, u32, Ptr);
    glDrawRangeElementsBaseVertex(u32, u32, u32, i32, u32, Ptr, i32);
    glEGLImageTargetTexStorageEXT(u32, Ptr, Ptr);
    glEGLImageTargetTexture2DOES(u32, Ptr);
    glEnableClientState(u32);
    glEnableIndexedEXT(u32, u32);
    glEndConditionalRender();
    glEndConditionalRenderNV();
    glEndQueryIndexed(u32, u32);
    glFramebufferParameteri(u32, u32, i32);
    glFramebufferTexture(u32, u32, u32, i32);
    glFramebufferTexture1D(u32, u32, u32, u32, i32);
    glFramebufferTexture2DMultisampleEXT(u32, u32, u32, u32, i32, i32);
    glFramebufferTexture3D(u32, u32, u32, u32, i32, i32);
    glFramebufferTexture3DOES(u32, u32, u32, u32, i32, i32);
    glGenProgramPipelines(i32, Ptr);
    glGetCompressedTexImage(u32, i32, Ptr);
    glGetMultisamplefv(u32, u32, Ptr);
    glGetnCompressedTexImageARB(u32, i32, i32, Ptr);
    glGetnTexImageARB(u32, i32, u32, u32, i32, Ptr);
    glGetProgramPipelineiv(u32, u32, Ptr);
    glGetQueryObjecti64v(u32, u32, Ptr);
    glGetQueryObjectiv(u32, u32, Ptr);
    glGetQueryObjectui64v(u32, u32, Ptr);
    glGetTexImage(u32, i32, u32, u32, Ptr);
    glImportMemoryFdEXT(u32, u64, u32, i32);
    glLineStipple(i32, u16);
    glLogicOp(u32);
    glMemoryBarrier(u32);
    glMemoryObjectParameterivEXT(u32, u32, Ptr);
    glMinSampleShading(f32);
    glMultiDrawArraysIndirect(u32, Ptr, i32, i32);
    glMultiDrawArraysIndirectCountARB(u32, Ptr, isize, i32, i32);
    glMultiDrawElementsIndirect(u32, u32, Ptr, i32, i32);
    glMultiDrawElementsIndirectCountARB(u32, u32, Ptr, isize, i32, i32);
    glPatchParameterfv(u32, Ptr);
    glPatchParameteri(u32, i32);
    glPixelTransferf(u32, f32);
    glPixelZoom(f32, f32);
    glPointParameteri(u32, i32);
    glPointSize(f32);
    glPolygonMode(u32, u32);
    glPolygonStipple(Ptr);
    glPrimitiveRestartIndex(u32);
    glPrimitiveRestartIndexNV(u32);
    glProvokingVertexEXT(u32);
    glQueryCounter(u32, u32);
    glReadnPixels(i32, i32, i32, i32, u32, u32, i32, Ptr);
    glReadnPixelsARB(i32, i32, i32, i32, u32, u32, i32, Ptr);
    glRenderbufferStorageMultisampleEXT(u32, i32, u32, i32, i32);
    glSampleMaski(u32, u32);
    glSamplerParameterIuiv(u32, u32, Ptr);
    glScissorIndexed(u32, i32, i32, i32, i32);
    glShadeModel(u32);
    glTexBuffer(u32, u32, u32);
    glTexBufferRange(u32, u32, u32, isize, isize);
    glTexImage1D(u32, i32, i32, i32, i32, u32, u32, Ptr);
    glTexImage2DMultisample(u32, i32, u32, i32, i32, u8);
    glTexImage3DMultisample(u32, i32, u32, i32, i32, i32, u8);
    glTexParameterIuiv(u32, u32, Ptr);
    glTexStorage1D(u32, i32, u32, i32);
    glTexStorage2DMultisample(u32, i32, u32, i32, i32, u8);
    glTexStorage3DMultisample(u32, i32, u32, i32, i32, i32, u8);
    glTexStorageMem2DEXT(u32, i32, u32, i32, i32, u32, u64);
    glTexSubImage1D(u32, i32, i32, i32, u32, u32, Ptr);
    glTextureBarrier();
    glTextureView(u32, u32, u32, u32, u32, u32, u32, u32);
    glUseProgramStages(u32, u32, u32);
    glValidateProgramPipeline(u32);
    glVertexAttribBinding(u32, u32);
    glVertexAttribFormat(u32, i32, u32, u8, u32);
    glVertexAttribIFormat(u32, i32, u32, u32);
    glVertexBindingDivisor(u32, u32);
    glViewportIndexedf(u32, f32, f32, f32, f32);
    glWindowPos2i(i32, i32);
}

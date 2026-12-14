//! C ABI for immutable, prepared Styio modules. See include/styio_config.h.

use std::{panic::catch_unwind, ptr, slice, str};
use styio_config::{
    Diagnostic, compile, compile_file,
    runtime::{Budget, PreparedModule, prepare},
};

pub struct Snapshot(PreparedModule);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Input {
    pub data: *const u8,
    pub len: usize,
}

#[repr(C)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

impl Bytes {
    const EMPTY: Self = Self {
        data: ptr::null(),
        len: 0,
    };

    fn new(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Self {
            data: Box::into_raw(bytes.into_boxed_slice()).cast(),
            len,
        }
    }
}

#[repr(C)]
pub struct LoadResult {
    pub snapshot: *mut Snapshot,
    pub error: Bytes,
}

#[repr(C)]
pub struct ByteResult {
    pub value: Bytes,
    pub error: Bytes,
}

enum Failure {
    Input(&'static str),
    Diagnostic(Diagnostic),
}

impl From<Diagnostic> for Failure {
    fn from(error: Diagnostic) -> Self {
        Self::Diagnostic(error)
    }
}

type Result<T> = std::result::Result<T, Failure>;

fn boundary<T>(
    operation: impl FnOnce() -> Result<T> + std::panic::UnwindSafe,
) -> std::result::Result<T, Bytes> {
    catch_unwind(operation)
        .unwrap_or(Err(Failure::Input("panic")))
        .map_err(|failure| {
            let json = match failure {
                Failure::Input(code) => serde_json::json!({"code": code}),
                Failure::Diagnostic(d) => serde_json::json!({"code": d.code, "span": d.span}),
            };
            Bytes::new(json.to_string().into_bytes())
        })
}

impl Input {
    unsafe fn text(&self) -> Result<&str> {
        if self.len == 0 {
            return Ok("");
        }
        if self.data.is_null() || self.len > isize::MAX as usize {
            return Err(Failure::Input("invalid-input"));
        }
        str::from_utf8(unsafe { slice::from_raw_parts(self.data, self.len) })
            .map_err(|_| Failure::Input("utf8"))
    }
}

fn load(
    operation: impl FnOnce() -> Result<styio_config::Module> + std::panic::UnwindSafe,
) -> LoadResult {
    match boundary(|| Ok(Snapshot(prepare(operation()?)?))) {
        Ok(snapshot) => LoadResult {
            snapshot: Box::into_raw(Box::new(snapshot)),
            error: Bytes::EMPTY,
        },
        Err(error) => LoadResult {
            snapshot: ptr::null_mut(),
            error,
        },
    }
}

/// # Safety
/// Each nonempty input must be null or readable and immutable for its stated length during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_compile(module: Input, source: Input) -> LoadResult {
    load(|| {
        Ok(compile(unsafe { module.text()? }, unsafe {
            source.text()?
        })?)
    })
}

/// # Safety
/// A nonempty path must be null or readable and immutable for its stated length during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_compile_file(path: Input) -> LoadResult {
    load(|| Ok(compile_file(unsafe { path.text()? })?))
}

unsafe fn output(
    snapshot: *const Snapshot,
    operation: impl FnOnce(&PreparedModule) -> Result<Vec<u8>> + std::panic::UnwindSafe,
) -> ByteResult {
    match boundary(|| {
        let handle = unsafe { snapshot.as_ref() }.ok_or(Failure::Input("null-snapshot"))?;
        operation(&handle.0)
    }) {
        Ok(bytes) => ByteResult {
            value: Bytes::new(bytes),
            error: Bytes::EMPTY,
        },
        Err(error) => ByteResult {
            value: Bytes::EMPTY,
            error,
        },
    }
}

/// # Safety
/// The snapshot must be null or remain live for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_snapshot_bytes(snapshot: *const Snapshot) -> ByteResult {
    unsafe { output(snapshot, |prepared| Ok(prepared.module().canonical_bytes())) }
}

/// # Safety
/// The snapshot must be null or remain live for this call. Each nonempty
/// input must be null or readable and immutable for its stated length during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_call(
    snapshot: *const Snapshot,
    name: Input,
    arguments: Input,
    steps: usize,
    depth: usize,
) -> ByteResult {
    unsafe {
        output(snapshot, |prepared| {
            if arguments.len > styio_config::MAX_BYTES {
                return Err(Failure::Input("size"));
            }
            let name = name.text()?;
            let args: Vec<serde_json::Value> =
                serde_json::from_str(arguments.text()?).map_err(|_| Failure::Input("arguments"))?;
            let value = prepared.evaluate(name, &args, Budget { steps, depth })?;
            serde_json::to_vec(&value).map_err(|_| Failure::Input("json"))
        })
    }
}

/// # Safety
/// Pass null or a live snapshot returned by this library exactly once, after all readers finish.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_snapshot_free(snapshot: *mut Snapshot) {
    if !snapshot.is_null() {
        drop(unsafe { Box::from_raw(snapshot) });
    }
}

/// # Safety
/// Pass a null buffer or an unmodified owned result buffer exactly once, after all readers finish.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn styio_config_bytes_free(bytes: Bytes) {
    if !bytes.data.is_null() {
        let slice = ptr::slice_from_raw_parts_mut(bytes.data.cast_mut(), bytes.len);
        drop(unsafe { Box::from_raw(slice) });
    }
}

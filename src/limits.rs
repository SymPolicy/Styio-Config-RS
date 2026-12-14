/// Maximum byte length of a source, IR document or serialized argument list.
pub const MAX_BYTES: usize = 16 << 20;

pub(crate) const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PACKAGE_BYTES: usize = 63;
pub(crate) const MAX_MODULE_BYTES: usize = 512;
pub(crate) const MAX_IDENT_BYTES: usize = 255;
pub(crate) const MAX_SECRET_REF_BYTES: usize = 128;
pub(crate) const MAX_TOKENS: usize = 200_000;
pub(crate) const MAX_REGEX_REPETITIONS: u32 = 1000;
pub(crate) const DEPTH: usize = 48;
pub(crate) const DEFAULT_STEPS: usize = 10_000_000;
pub(crate) const MATERIALIZATION_BUDGET: usize = MAX_BYTES * 4;

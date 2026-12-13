//! Host-triggered reloads. No polling or resolution of Styio capability references.

use crate::{
    Diagnostic, ORIGIN, Result, compile_file,
    runtime::{PreparedModule, prepare},
};
use serde::de::DeserializeOwned;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
};

/// Pin this object across a request to keep rules and data consistent.
pub struct Generation<T> {
    pub generation: u64,
    pub value: T,
    pub prepared: PreparedModule,
}

pub struct HotReloadStore<T> {
    source: Source,
    writer: Mutex<()>,
    current: RwLock<Arc<Generation<T>>>,
}

struct Source {
    entry: PathBuf,
    env: Option<String>,
    export: String,
}

fn redacted(error: Diagnostic) -> Diagnostic {
    let mut e = error.span.error(&error.code, "configuration rejected");
    e.additional = error
        .additional
        .into_vec()
        .into_iter()
        .map(redacted)
        .collect();
    e
}

impl Source {
    fn read<T: DeserializeOwned>(&self, generation: u64) -> Result<Generation<T>> {
        let override_path = self
            .env
            .as_ref()
            .and_then(std::env::var_os)
            .map(PathBuf::from);
        let module =
            compile_file(override_path.as_ref().unwrap_or(&self.entry)).map_err(redacted)?;
        let prepared = prepare(module).map_err(redacted)?;
        let module = prepared.module();
        let key = format!("{}.{}", module.module, self.export);
        let entry = module
            .values
            .get(&key)
            .ok_or_else(|| ORIGIN.error("reload-export", "missing configuration export"))?;
        let value = if matches!(&entry.ty, crate::ir::Type::Name(t) if t == &format!("{}.StyioConfig_{}", module.module, self.export))
            && let Some(fields) = entry.value.as_object()
        {
            // A group has identifier keys. Track the active key, never the
            // deserializer's error text, which can contain the rejected value.
            let current = std::cell::Cell::new(None);
            let mut iter = fields.iter();
            let pairs = std::iter::from_fn(|| {
                let next = iter.next();
                current.set(next.map(|(name, _)| name));
                next.map(|(name, value)| (name.as_str(), value))
            });
            let map = serde::de::value::MapDeserializer::<_, serde_json::Error>::new(pairs);
            let mut ignored = None;
            let decoded = serde_ignored::deserialize(map, |_| {
                ignored = ignored.or(current.get());
            });
            if let Some(name) = ignored {
                return Err(ORIGIN.error(
                    "reload-decode",
                    format!("unknown field in {}.{name}", self.export),
                ));
            }
            decoded.map_err(|_| {
                let message = match current.get() {
                    Some(field) => format!("invalid field {}.{field}", self.export),
                    None => format!("configuration type mismatch in {}", self.export),
                };
                ORIGIN.error("reload-decode", message)
            })?
        } else {
            let mut ignored = false;
            let value = serde_ignored::deserialize(&entry.value, |_| ignored = true)
                .map_err(|_| ORIGIN.error("reload-decode", "configuration type mismatch"))?;
            if ignored {
                return Err(ORIGIN.error("reload-decode", "unknown configuration field"));
            }
            value
        };
        Ok(Generation {
            generation,
            value,
            prepared,
        })
    }
}

impl<T: DeserializeOwned> HotReloadStore<T> {
    /// Decode the named (unqualified) value export. Initial failures return no store.
    pub fn load(entry: impl Into<PathBuf>, export: &str) -> Result<Self> {
        Self::open(entry.into(), export, None)
    }

    /// Use the host-selected environment variable as an entry path override on
    /// every load. Only an unset variable falls back to the default entry.
    pub fn load_with_env(entry: impl Into<PathBuf>, export: &str, variable: &str) -> Result<Self> {
        if variable.is_empty() || variable.contains(['=', '\0']) {
            return Err(ORIGIN.error("reload-env", "invalid override variable"));
        }
        Self::open(entry.into(), export, Some(variable.to_owned()))
    }

    fn open(entry: PathBuf, export: &str, env: Option<String>) -> Result<Self> {
        let source = Source {
            entry,
            env,
            export: export.to_owned(),
        };
        let current = RwLock::new(Arc::new(source.read(1)?));
        Ok(Self {
            source,
            writer: Mutex::new(()),
            current,
        })
    }

    pub fn snapshot(&self) -> Arc<Generation<T>> {
        Arc::clone(&self.current.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Serialize writers through compilation to prevent a slow older load from
    /// superseding a newer one. Readers only synchronize on the pointer swap.
    pub fn reload(&self) -> Result<Arc<Generation<T>>> {
        self.publish(None)
    }

    /// Ignore repeated or stale watcher notifications, including reordered writes.
    pub fn reload_generation(&self, generation: u64) -> Result<Arc<Generation<T>>> {
        self.publish(Some(generation))
    }
    fn publish(&self, requested: Option<u64>) -> Result<Arc<Generation<T>>> {
        let writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let previous = self.snapshot();
        if requested.is_some_and(|n| n <= previous.generation) {
            return Ok(previous);
        }
        let generation = if let Some(n) = requested {
            n
        } else {
            previous
                .generation
                .checked_add(1)
                .ok_or_else(|| ORIGIN.error("reload-generation", "generation exhausted"))?
        };
        let next = Arc::new(self.source.read(generation)?);
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::clone(&next);
        drop(writer);
        drop(previous);
        Ok(next)
    }
}

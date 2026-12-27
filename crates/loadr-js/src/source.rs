//! Script sources shared by every VU's V8 isolate: one copy of the text, and
//! the compiled code of the first VU that ran it.

use std::collections::HashMap;
use std::ffi::c_char;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use v8::script_compiler::{self, CachedData, CompileOptions, NoCacheReason};

use crate::node_resolve::{self, Format};
use crate::{remote, typescript};

/// Text in one of V8's own encodings, so isolates can use it in place.
#[derive(Debug)]
enum Text {
    Latin1(Arc<[u8]>),
    Utf16(Arc<[u16]>),
}

#[derive(Debug)]
pub struct Source {
    text: Text,
    code: OnceLock<Vec<u8>>,
    /// Set for modules on first use when only their syntax can tell.
    pub is_esm: OnceLock<bool>,
}

unsafe extern "C" fn release_latin1(data: *mut c_char, len: usize) {
    // SAFETY: `data` and `len` come from `Arc::into_raw` in `Source::text`.
    drop(unsafe { Arc::from_raw(std::ptr::slice_from_raw_parts(data as *const u8, len)) });
}

unsafe extern "C" fn release_utf16(data: *mut u16, len: usize) {
    // SAFETY: as above.
    drop(unsafe { Arc::from_raw(std::ptr::slice_from_raw_parts(data as *const u16, len)) });
}

impl Source {
    pub fn new(source: &str) -> Self {
        let latin1: Option<Vec<u8>> = source.chars().map(|c| u8::try_from(c).ok()).collect();
        Source {
            text: match latin1 {
                Some(bytes) => Text::Latin1(bytes.into()),
                None => Text::Utf16(source.encode_utf16().collect()),
            },
            code: OnceLock::new(),
            is_esm: OnceLock::new(),
        }
    }

    pub fn text<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::String>> {
        // SAFETY: V8 owns one reference and never writes through the pointer;
        // the destructor gives the reference back. `Arc` contents are immutable
        // and may be released on any thread.
        unsafe {
            match &self.text {
                Text::Latin1(text) if text.is_empty() => Some(v8::String::empty(scope)),
                Text::Latin1(text) => {
                    let data = Arc::into_raw(Arc::clone(text));
                    let start = data as *const u8 as *mut c_char;
                    v8::String::new_external_onebyte_raw(scope, start, text.len(), release_latin1)
                }
                Text::Utf16(text) => {
                    let data = Arc::into_raw(Arc::clone(text));
                    let start = data as *const u16 as *mut u16;
                    v8::String::new_external_twobyte_raw(scope, start, text.len(), release_utf16)
                }
            }
        }
    }

    /// Hand the text, and code compiled earlier if there is any, to `compile`.
    fn compile<'s, T>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        name: &str,
        is_module: bool,
        compile: impl FnOnce(
            &mut v8::PinScope<'s, '_>,
            &mut script_compiler::Source,
            CompileOptions,
        ) -> Option<T>,
    ) -> Option<T> {
        let text = self.text(scope)?;
        let name = v8::String::new(scope, name)?.into();
        let origin = v8::ScriptOrigin::new(
            scope, name, 0, 0, false, 0, None, false, false, is_module, None,
        );
        let origin = Some(&origin);
        match self.code.get() {
            // V8 checks the data and compiles normally if it does not fit.
            Some(code) => compile(
                scope,
                &mut script_compiler::Source::new_with_cached_data(
                    text,
                    origin,
                    CachedData::new(code),
                ),
                CompileOptions::ConsumeCodeCache,
            ),
            None => compile(
                scope,
                &mut script_compiler::Source::new(text, origin),
                CompileOptions::NoCompileOptions,
            ),
        }
    }

    pub fn compile_module<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        name: &str,
    ) -> Option<v8::Local<'s, v8::Module>> {
        self.compile(scope, name, true, |scope, source, options| {
            script_compiler::compile_module2(scope, source, options, NoCacheReason::NoReason)
        })
    }

    /// Compile as the body of a function with these parameters.
    pub fn compile_function<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        name: &str,
        parameters: &[&str],
    ) -> Option<v8::Local<'s, v8::Function>> {
        let parameters: Vec<_> = parameters
            .iter()
            .map(|name| v8::String::new(scope, name))
            .collect::<Option<_>>()?;
        self.compile(scope, name, false, |scope, source, options| {
            let reason = NoCacheReason::NoReason;
            script_compiler::compile_function(scope, source, &parameters, &[], options, reason)
        })
    }

    /// Keep compiled code for the next VU. Called once the code has run, so it
    /// covers the functions that V8 only compiles when they are first called.
    pub fn keep_code(&self, create: impl FnOnce() -> Option<v8::UniqueRef<CachedData<'static>>>) {
        if self.code.get().is_none() {
            if let Some(code) = create() {
                let _ = self.code.set(code.to_vec());
            }
        }
    }
}

/// The files a test has loaded, by absolute path.
#[derive(Debug, Default)]
pub struct Sources(Mutex<HashMap<String, Arc<Source>>>);

impl Sources {
    pub fn load(&self, path: &str) -> Result<Arc<Source>, String> {
        if let Some(source) = self.get(path) {
            return Ok(source);
        }
        let text = if remote::is_remote(path) {
            remote::fetch(path)?
        } else {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read module {path}: {e}"))?;
            loadr_core::script::needs_file(Path::new(path));
            text
        };
        let text = typescript::to_javascript(text, Path::new(path))?;
        // CLI entry points of packages start with a shebang.
        let source = Source::new(&match text.strip_prefix("#!") {
            Some(rest) => format!("//{rest}"),
            None => text,
        });
        match node_resolve::format(Path::new(path)) {
            Format::Esm => drop(source.is_esm.set(true)),
            Format::CommonJs => drop(source.is_esm.set(false)),
            Format::Detect => {}
        }
        let source = Arc::new(source);
        self.0.lock().insert(path.to_string(), Arc::clone(&source));
        Ok(source)
    }

    pub fn any(&self) -> bool {
        !self.0.lock().is_empty()
    }

    pub fn get(&self, path: &str) -> Option<Arc<Source>> {
        self.0.lock().get(path).cloned()
    }
}

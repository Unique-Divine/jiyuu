//! TypeScript and JavaScript standard-library entries used by the resolver.

use std::ffi::{CStr, c_char, c_int};
use std::ptr::null;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::native_type_registry::{Arena, TypeRegistry, cbm_arena_strndup};
use crate::ts_registry_population::{array, finish, slots};
use crate::ts_type_text::ffi::{
    cbm_type_func, cbm_type_template, cbm_type_type_param, mark_written,
};

type Names = *const *const c_char;

#[repr(C)]
struct Method {
    name: *const c_char,
    returns: Type,
}

type RegisterType = unsafe extern "C" fn(
    *mut TypeRegistry,
    *mut Arena,
    *const c_char,
    *const *const c_char,
    usize,
    *const Method,
    usize,
);
type RegisterMethod = unsafe extern "C" fn(
    *mut TypeRegistry,
    *mut Arena,
    *const c_char,
    *const c_char,
    Type,
);

#[repr(C)]
struct LegacyOps {
    register_type: RegisterType,
    register_method: RegisterMethod,
    patch_array_method: RegisterMethod,
}

#[repr(C)]
struct MethodSlot {
    qn: *const c_char,
    signature: *mut Type,
}

#[repr(C)]
struct Operations {
    join: unsafe extern "C" fn(
        *mut Arena,
        *const c_char,
        *const c_char,
    ) -> *const c_char,
    add_type: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *const c_char,
        Names,
        Names,
        Names,
    ),
    add_method: unsafe extern "C" fn(
        *mut TypeRegistry,
        *const c_char,
        *const c_char,
        *const c_char,
        Type,
        c_int,
    ),
    method_at: unsafe extern "C" fn(*mut TypeRegistry, c_int) -> MethodSlot,
}

enum SeedRows<'a> {
    Rust(&'a Operations),
    C(&'a LegacyOps),
}

struct Registry<'a> {
    native: *mut TypeRegistry,
    arena: *mut Arena,
    rows: SeedRows<'a>,
}

impl Registry<'_> {
    fn builtin(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_builtin(self.arena.cast(), name.as_ptr()) }
    }

    fn named(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_named(self.arena.cast(), name.as_ptr()) }
    }

    fn parameter(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_type_param(self.arena.cast(), name.as_ptr()) }
    }

    fn template<const N: usize>(&self, name: &CStr, args: [Type; N]) -> Type {
        mark_written(&args);
        // SAFETY: All arguments belong to the arena. The constructor copies N slots.
        unsafe {
            cbm_type_template(
                self.arena.cast(),
                name.as_ptr(),
                args.as_ptr(),
                N as c_int,
            )
        }
    }

    fn function(&self, name: &'static CStr, param: Type, returns: Type) -> Type {
        let names = [name.as_ptr(), null()];
        let params = [param, null()];
        let returns = [returns, null()];
        mark_written(&names);
        mark_written(&params);
        mark_written(&returns);
        // SAFETY: Names are static and the constructor copies the three terminated arrays.
        unsafe {
            cbm_type_func(
                self.arena.cast(),
                names.as_ptr(),
                params.as_ptr(),
                returns.as_ptr(),
            )
        }
    }

    fn group<const P: usize, const M: usize>(
        &self,
        name: &CStr,
        parameters: [&'static CStr; P],
        methods: [(&CStr, Type); M],
    ) {
        let parameters = parameters.map(CStr::as_ptr);
        let methods = methods.map(|(name, returns)| Method {
            name: name.as_ptr(),
            returns,
        });
        // SAFETY: The registry and arena stay live. All seed names are NUL-terminated.
        unsafe {
            match self.rows {
                SeedRows::Rust(ops) => {
                    self.add_type(ops, name, &parameters, &methods)
                }
                SeedRows::C(ops) => {
                    mark_written(&parameters);
                    mark_written(&methods);
                    (ops.register_type)(
                        self.native,
                        self.arena,
                        name.as_ptr(),
                        parameters.as_ptr(),
                        P,
                        methods.as_ptr(),
                        M,
                    );
                }
            }
        }
    }

    fn method(&self, owner: &CStr, name: &CStr, returns: Type) {
        // SAFETY: The names are live and the return type belongs to the arena.
        unsafe {
            match self.rows {
                SeedRows::Rust(ops) => {
                    self.add_method(ops, owner, name, returns)
                }
                SeedRows::C(ops) => (ops.register_method)(
                    self.native,
                    self.arena,
                    owner.as_ptr(),
                    name.as_ptr(),
                    returns,
                ),
            }
        }
    }

    unsafe fn copy_name(&self, name: &CStr) -> *const c_char {
        // SAFETY: The name has exactly this many bytes before its terminator.
        unsafe {
            cbm_arena_strndup(self.arena, name.as_ptr(), name.to_bytes().len())
        }
    }

    unsafe fn add_type(
        &self,
        ops: &Operations,
        name: &CStr,
        params: &[*const c_char],
        methods: &[Method],
    ) {
        // SAFETY: Seed names stay live. The arena owns all arrays lent to the registry.
        unsafe {
            let qn = self.copy_name(name);
            let short = self.copy_name(name);
            let params = array(self.arena, params.iter().copied(), params.len());
            let count = methods.len();
            let qns: *mut *const c_char = slots(self.arena, count + 1);
            let names: *mut *const c_char = slots(self.arena, count + 1);
            let (names, qns) = if !names.is_null() && !qns.is_null() {
                for (i, method) in methods.iter().enumerate() {
                    names
                        .add(i)
                        .write(self.copy_name(CStr::from_ptr(method.name)));
                    qns.add(i).write((ops.join)(
                        self.arena,
                        name.as_ptr(),
                        method.name,
                    ));
                }
                (finish(names, count), finish(qns, count))
            } else {
                (null(), null())
            };
            (ops.add_type)(self.native, qn, short, params, names, qns);
            for method in methods {
                self.add_method(
                    ops,
                    name,
                    CStr::from_ptr(method.name),
                    method.returns,
                );
            }
        }
    }

    unsafe fn add_method(
        &self,
        ops: &Operations,
        owner: &CStr,
        name: &CStr,
        returns: Type,
    ) {
        // SAFETY: The names are live and the native constructors use this arena.
        unsafe {
            let qn = (ops.join)(self.arena, owner.as_ptr(), name.as_ptr());
            let name = self.copy_name(name);
            let owner = self.copy_name(owner);
            let returns = if returns.is_null() {
                cbm_type_unknown()
            } else {
                returns
            };
            let returns = [returns, null()];
            mark_written(&returns);
            let signature = cbm_type_func(
                self.arena.cast(),
                null(),
                null(),
                returns.as_ptr(),
            );
            (ops.add_method)(self.native, qn, name, owner, signature, -1);
        }
    }

    fn patch_method(&self, owner: &CStr, name: &CStr, signature: Type) {
        // SAFETY: The native lookup lends each row's signature slot until the
        // next mutation. This scan only writes to the first matching slot.
        unsafe {
            match self.rows {
                SeedRows::C(ops) => (ops.patch_array_method)(
                    self.native,
                    self.arena,
                    owner.as_ptr(),
                    name.as_ptr(),
                    signature,
                ),
                SeedRows::Rust(ops) => {
                    let qn =
                        (ops.join)(self.arena, owner.as_ptr(), name.as_ptr());
                    if qn.is_null() {
                        return;
                    }
                    let qn = CStr::from_ptr(qn);
                    for i in 0.. {
                        let row = (ops.method_at)(self.native, i);
                        if row.signature.is_null() {
                            break;
                        }
                        if !row.qn.is_null() && CStr::from_ptr(row.qn) == qn {
                            row.signature.write(signature);
                            break;
                        }
                    }
                }
            }
        }
    }

    fn seed(&self) {
        let string = self.builtin(c"string");
        let number = self.builtin(c"number");
        let boolean = self.builtin(c"boolean");
        let void = self.builtin(c"void");
        // SAFETY: The native unknown singleton has static lifetime.
        let unknown = unsafe { cbm_type_unknown() };

        let t = self.parameter(c"T");
        let u = self.parameter(c"U");
        let array_t = self.template(c"Array", [t]);
        let array_u = self.template(c"Array", [u]);
        self.group(
            c"Array",
            [c"T"],
            [
                (c"push", number),
                (c"pop", t),
                (c"shift", t),
                (c"unshift", number),
                (c"slice", array_t),
                (c"splice", array_t),
                (c"concat", array_t),
                (c"join", string),
                (c"indexOf", number),
                (c"includes", boolean),
                (c"forEach", void),
                (c"map", array_u),
                (c"filter", array_t),
                (c"find", t),
                (c"findIndex", number),
                (c"reduce", u),
                (c"some", boolean),
                (c"every", boolean),
                (c"sort", array_t),
                (c"reverse", array_t),
                (c"at", t),
                (c"flat", array_t),
                (c"flatMap", array_t),
            ],
        );
        for (name, returns, callback_return) in [
            (c"forEach", void, void),
            (c"map", array_u, u),
            (c"filter", array_t, boolean),
            (c"find", t, boolean),
            (c"findIndex", number, boolean),
            (c"some", boolean, boolean),
            (c"every", boolean, boolean),
            (c"flatMap", array_t, u),
            (c"sort", array_t, number),
            (c"reduce", u, u),
        ] {
            let callback = self.function(c"x", t, callback_return);
            let signature = self.function(c"callback", callback, returns);
            self.patch_method(c"Array", name, signature);
        }

        let promise_t = self.template(c"Promise", [self.parameter(c"T")]);
        self.group(
            c"Promise",
            [c"T"],
            [
                (c"then", promise_t),
                (c"catch", promise_t),
                (c"finally", promise_t),
            ],
        );

        let map_value = self.parameter(c"V");
        let map_kv =
            self.template(c"Map", [self.parameter(c"K"), self.parameter(c"V")]);
        self.group(
            c"Map",
            [c"K", c"V"],
            [
                (c"get", map_value),
                (c"set", map_kv),
                (c"has", boolean),
                (c"delete", boolean),
                (c"clear", void),
                (c"forEach", void),
            ],
        );

        let set_t = self.template(c"Set", [self.parameter(c"T")]);
        self.group(
            c"Set",
            [c"T"],
            [
                (c"add", set_t),
                (c"has", boolean),
                (c"delete", boolean),
                (c"clear", void),
                (c"forEach", void),
            ],
        );

        let iterator_methods = |returns| {
            [
                (c"next", returns),
                (c"return", returns),
                (c"throw", returns),
            ]
        };
        let t = self.parameter(c"T");
        self.group(c"Iterator", [c"T"], iterator_methods(t));
        self.group(c"Iterable", [c"T"], []);
        let promise_t = self.template(c"Promise", [self.parameter(c"T")]);
        self.group(c"AsyncIterator", [c"T"], iterator_methods(promise_t));
        self.group(c"AsyncIterable", [c"T"], iterator_methods(promise_t));
        let t = self.parameter(c"T");
        self.group(c"Generator", [c"T"], iterator_methods(t));
        self.group(c"AsyncGenerator", [c"T"], iterator_methods(t));

        let array_string = self.template(c"Array", [string]);
        self.group(
            c"String",
            [],
            [
                (c"charAt", string),
                (c"charCodeAt", number),
                (c"concat", string),
                (c"includes", boolean),
                (c"indexOf", number),
                (c"lastIndexOf", number),
                (c"padStart", string),
                (c"padEnd", string),
                (c"repeat", string),
                (c"replace", string),
                (c"slice", string),
                (c"split", array_string),
                (c"startsWith", boolean),
                (c"endsWith", boolean),
                (c"substring", string),
                (c"toLowerCase", string),
                (c"toUpperCase", string),
                (c"trim", string),
                (c"trimStart", string),
                (c"trimEnd", string),
                (c"match", string),
                (c"matchAll", string),
                (c"normalize", string),
                (c"at", string),
            ],
        );
        self.group(
            c"console",
            [],
            [c"log", c"error", c"warn", c"info", c"debug"]
                .map(|name| (name, void)),
        );
        self.group(c"JSON", [], [(c"parse", unknown), (c"stringify", string)]);

        self.group(
            c"Object",
            [],
            [
                (c"keys", self.template(c"Array", [string])),
                (c"values", self.template(c"Array", [unknown])),
                (c"entries", self.template(c"Array", [unknown])),
                (c"assign", unknown),
                (c"freeze", unknown),
                (c"isFrozen", boolean),
                (c"create", unknown),
                (c"getPrototypeOf", unknown),
            ],
        );
        self.group(
            c"Number",
            [],
            [
                (c"toString", string),
                (c"toFixed", string),
                (c"toExponential", string),
                (c"toPrecision", string),
                (c"valueOf", number),
            ],
        );
        self.group(
            c"Boolean",
            [],
            [(c"toString", string), (c"valueOf", boolean)],
        );
        self.group(
            c"Date",
            [],
            [
                (c"toISOString", string),
                (c"toString", string),
                (c"toJSON", string),
                (c"toDateString", string),
                (c"toTimeString", string),
                (c"getTime", number),
                (c"valueOf", number),
                (c"getFullYear", number),
                (c"getMonth", number),
                (c"getDate", number),
                (c"getDay", number),
                (c"getHours", number),
                (c"getMinutes", number),
                (c"getSeconds", number),
                (c"getMilliseconds", number),
                (c"setFullYear", number),
                (c"setMonth", number),
                (c"setDate", number),
                (c"setHours", number),
                (c"setMinutes", number),
                (c"setSeconds", number),
            ],
        );
        self.group(
            c"RegExp",
            [],
            [
                (c"test", boolean),
                (c"exec", unknown),
                (c"toString", string),
                (c"compile", unknown),
            ],
        );
        self.group(c"Error", [], [(c"toString", string)]);
        self.group(
            c"Math",
            [],
            [
                c"floor", c"ceil", c"round", c"trunc", c"abs", c"sqrt", c"cbrt",
                c"pow", c"exp", c"log", c"log2", c"log10", c"sin", c"cos",
                c"tan", c"asin", c"acos", c"atan", c"atan2", c"min", c"max",
                c"random", c"hypot", c"sign",
            ]
            .map(|name| (name, number)),
        );

        let t = self.parameter(c"T");
        let promise_t = self.template(c"Promise", [t]);
        let array_t = self.template(c"Array", [t]);
        let promise_array_t = self.template(c"Promise", [array_t]);
        for (name, returns) in [
            (c"resolve", promise_t),
            (c"all", promise_array_t),
            (c"reject", promise_t),
            (c"race", promise_t),
            (c"allSettled", promise_array_t),
        ] {
            self.method(c"Promise", name, returns);
        }
        for (name, returns) in
            [(c"from", array_t), (c"isArray", boolean), (c"of", array_t)]
        {
            self.method(c"Array", name, returns);
        }

        self.seed_dom(void, boolean, string, number, unknown);
    }

    fn seed_dom(
        &self,
        void: Type,
        boolean: Type,
        string: Type,
        number: Type,
        unknown: Type,
    ) {
        self.group(
            c"EventTarget",
            [],
            [
                (c"addEventListener", void),
                (c"removeEventListener", void),
                (c"dispatchEvent", boolean),
            ],
        );
        let node = self.named(c"Node");
        self.group(
            c"Node",
            [],
            [
                (c"appendChild", node),
                (c"removeChild", node),
                (c"replaceChild", node),
                (c"cloneNode", node),
                (c"contains", boolean),
                (c"hasChildNodes", boolean),
                (c"addEventListener", void),
                (c"removeEventListener", void),
                (c"dispatchEvent", boolean),
            ],
        );

        let element = self.named(c"Element");
        let elements = self.template(c"NodeList", [element]);
        self.group(
            c"Element",
            [],
            [
                (c"getAttribute", string),
                (c"setAttribute", void),
                (c"removeAttribute", void),
                (c"hasAttribute", boolean),
                (c"querySelector", element),
                (c"querySelectorAll", elements),
                (c"closest", element),
                (c"matches", boolean),
                (c"appendChild", element),
                (c"removeChild", element),
                (c"replaceChild", element),
                (c"addEventListener", void),
                (c"removeEventListener", void),
                (c"dispatchEvent", boolean),
                (c"getBoundingClientRect", unknown),
                (c"scrollIntoView", void),
                (c"focus", void),
                (c"blur", void),
                (c"click", void),
                (c"remove", void),
            ],
        );

        let html = self.named(c"HTMLElement");
        self.group(
            c"HTMLElement",
            [],
            [
                (c"getAttribute", string),
                (c"setAttribute", void),
                (c"querySelector", html),
                (c"querySelectorAll", self.template(c"NodeList", [html])),
                (c"closest", html),
                (c"addEventListener", void),
                (c"removeEventListener", void),
                (c"click", void),
                (c"focus", void),
                (c"blur", void),
                (c"remove", void),
            ],
        );
        self.group(
            c"Document",
            [],
            [
                (c"getElementById", html),
                (c"querySelector", html),
                (c"querySelectorAll", self.template(c"NodeList", [html])),
                (
                    c"getElementsByClassName",
                    self.template(c"HTMLCollection", [html]),
                ),
                (
                    c"getElementsByTagName",
                    self.template(c"HTMLCollection", [html]),
                ),
                (c"createElement", html),
                (c"createTextNode", node),
                (c"createDocumentFragment", node),
                (c"addEventListener", void),
                (c"removeEventListener", void),
            ],
        );
        self.group(
            c"Event",
            [],
            [
                (c"preventDefault", void),
                (c"stopPropagation", void),
                (c"stopImmediatePropagation", void),
                (
                    c"composedPath",
                    self.template(c"Array", [self.named(c"EventTarget")]),
                ),
            ],
        );
        self.group(
            c"Response",
            [],
            [
                (c"json", self.template(c"Promise", [unknown])),
                (c"text", self.template(c"Promise", [string])),
                (c"blob", self.template(c"Promise", [unknown])),
                (c"arrayBuffer", self.template(c"Promise", [unknown])),
                (c"formData", self.template(c"Promise", [unknown])),
                (c"clone", self.named(c"Response")),
            ],
        );
        self.group(
            c"Window",
            [],
            [
                (c"addEventListener", void),
                (c"removeEventListener", void),
                (c"alert", void),
                (c"confirm", boolean),
                (c"prompt", string),
                (
                    c"fetch",
                    self.template(c"Promise", [self.named(c"Response")]),
                ),
                (c"setTimeout", number),
                (c"clearTimeout", void),
                (c"setInterval", number),
                (c"clearInterval", void),
                (c"requestAnimationFrame", number),
                (c"cancelAnimationFrame", void),
            ],
        );
    }
}

/// # Safety
/// The caller supplies a live registry and arena, and callbacks that borrow
/// them for this call.
#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_stdlib_register(
    native: *mut TypeRegistry,
    arena: *mut Arena,
    ops: &Operations,
) {
    Registry {
        native,
        arena,
        rows: SeedRows::Rust(ops),
    }
    .seed();
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_rust_ts_stdlib_register_legacy(
    native: *mut TypeRegistry,
    arena: *mut Arena,
    ops: &LegacyOps,
) {
    Registry {
        native,
        arena,
        rows: SeedRows::C(ops),
    }
    .seed();
}

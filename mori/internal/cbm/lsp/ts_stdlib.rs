//! TypeScript and JavaScript standard-library entries used by the resolver.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use crate::go_eval::native::{
    Type, cbm_type_builtin, cbm_type_named, cbm_type_unknown,
};
use crate::native_type_registry::TypeRegistry;
use crate::ts_type_text::ffi::{
    cbm_type_func, cbm_type_template, cbm_type_type_param, mark_written,
};

type Arena = *mut c_void;

#[repr(C)]
struct Method {
    name: *const c_char,
    returns: Type,
}

type RegisterType = unsafe extern "C" fn(
    *mut TypeRegistry,
    Arena,
    *const c_char,
    *const *const c_char,
    usize,
    *const Method,
    usize,
);
type RegisterMethod = unsafe extern "C" fn(
    *mut TypeRegistry,
    Arena,
    *const c_char,
    *const c_char,
    Type,
);

struct Registry {
    native: *mut TypeRegistry,
    arena: Arena,
    register_type: RegisterType,
    register_method: RegisterMethod,
    patch_array_method: RegisterMethod,
}

impl Registry {
    fn builtin(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_builtin(self.arena, name.as_ptr()) }
    }

    fn named(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_named(self.arena, name.as_ptr()) }
    }

    fn parameter(&self, name: &CStr) -> Type {
        // SAFETY: The resolver lends a live arena and the constructor copies the name.
        unsafe { cbm_type_type_param(self.arena, name.as_ptr()) }
    }

    fn template<const N: usize>(&self, name: &CStr, args: [Type; N]) -> Type {
        mark_written(&args);
        // SAFETY: All arguments belong to the arena. The constructor copies N slots.
        unsafe {
            cbm_type_template(
                self.arena,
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
                self.arena,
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
        mark_written(&parameters);
        mark_written(&methods);
        // SAFETY: The registry and arena stay live. The callback copies method names
        // and parameter pointers from the counted arrays before returning.
        unsafe {
            (self.register_type)(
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

    fn method(&self, owner: &CStr, name: &CStr, returns: Type) {
        // SAFETY: The callback copies the names and borrows an arena-owned return type.
        unsafe {
            (self.register_method)(
                self.native,
                self.arena,
                owner.as_ptr(),
                name.as_ptr(),
                returns,
            )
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
            // SAFETY: The callback borrows the live registry and signature.
            unsafe {
                (self.patch_array_method)(
                    self.native,
                    self.arena,
                    c"Array".as_ptr(),
                    name.as_ptr(),
                    signature,
                );
            }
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
    arena: Arena,
    register_type: RegisterType,
    register_method: RegisterMethod,
    patch_array_method: RegisterMethod,
) {
    Registry {
        native,
        arena,
        register_type,
        register_method,
        patch_array_method,
    }
    .seed();
}

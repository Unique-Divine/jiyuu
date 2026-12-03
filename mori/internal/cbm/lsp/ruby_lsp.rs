//! Ruby's file-local resolver. Collect declarations, infer instance-variable
//! types, then resolve calls in AST order.

use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::{mem, ptr, slice};

use crate::native_tree::{BorrowedNode as Node, RawNode};
use crate::native_type_registry::{
    Arena, RegisteredFunc, RegisteredType, TypeRegistry, cbm_arena_strdup,
    cbm_registry_finalize_into, cbm_registry_lookup_func,
    cbm_registry_lookup_method, cbm_registry_lookup_symbol,
    cbm_registry_lookup_type,
};
use crate::ruby_lookup::{Ancestry, Lookup, MixinKind, Search, Side};

const EVAL_LIMIT: u32 = 8;
const WALK_LIMIT: u32 = 512;
const HIGH_CONFIDENCE: f32 = 0.95;
const TYPED_CONFIDENCE: f32 = 0.90;

#[repr(C)]
struct Native {
    module_qn: *const c_char,
    registry: *mut TypeRegistry,
    index_arena: *mut Arena,
    arena: *mut Arena,
    calls: *mut c_void,
    lookup_limit: u32,
    debug: bool,
}

#[repr(C)]
struct Stats {
    classes: usize,
    mixins: usize,
    lookup_steps: u64,
}

#[repr(C)]
struct MethodView {
    qn: *const c_char,
    return_qn: *const c_char,
    return_known: bool,
}

unsafe extern "C" {
    fn cbm_ffi_mark_written(address: *const c_void, size: usize);
    fn cbm_ruby_lsp_type_qn(ty: *const RegisteredType) -> *const c_char;
    fn cbm_ruby_lsp_method_view(method: *const RegisteredFunc) -> MethodView;
    fn cbm_ruby_lsp_add_method(
        registry: *mut TypeRegistry,
        qn: *const c_char,
        receiver: *const c_char,
        name: *const c_char,
    );
    fn cbm_ruby_lsp_emit(
        native: &Native,
        caller: *const c_char,
        callee: *const c_char,
        strategy: *const c_char,
        confidence: f32,
        start: u32,
        end: u32,
    );
}

fn native_string(text: &CStr) -> *const c_char {
    // SAFETY: The C string is initialized, including its terminator.
    unsafe {
        cbm_ffi_mark_written(
            text.as_ptr().cast(),
            text.to_bytes_with_nul().len(),
        )
    };
    text.as_ptr()
}

/// A non-null pointer must be a C string that outlives the returned borrow.
unsafe fn optional_string<'a>(text: *const c_char) -> Option<&'a CStr> {
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}

/// The native caller lends the file source, tree and registry for this call.
/// Only arena-owned strings are retained in the registry and output array.
#[unsafe(no_mangle)]
unsafe extern "C" fn mori_run_ruby_lsp(
    native: &Native,
    source: *const u8,
    source_len: usize,
    root: &RawNode,
) -> Stats {
    // SAFETY: The C entry point supplies a live tree, source and registry.
    let source = unsafe { slice::from_raw_parts(source, source_len) };
    let root = unsafe { Node::from_root(root) };
    let module_qn = unsafe { optional_string(native.module_qn) };
    let mut resolver = Resolver {
        native,
        source,
        module_qn,
        ancestry: Ancestry::default(),
        frame: Frame::default(),
        ivars: HashMap::new(),
        scopes: vec![HashMap::new()],
        scope_base: 0,
        caller: None,
        lookup_steps: Cell::new(0),
    };

    resolver.collect(root, 0);
    resolver
        .ancestry
        .finalize(|path| builtin_qn(native, path).map(CString::from));
    // SAFETY: Collection is finished and this call owns the mutable registry.
    unsafe { cbm_registry_finalize_into(native.registry, native.index_arena) };
    resolver.collect_ivars(root, 0);
    resolver.resolve(root, 0);

    let (classes, mixins) = if native.debug {
        resolver.ancestry.counts()
    } else {
        (0, 0)
    };
    Stats {
        classes,
        mixins,
        lookup_steps: resolver.lookup_steps.get(),
    }
}

fn builtin_qn<'a>(native: &'a Native, path: &CStr) -> Option<&'a CStr> {
    // SAFETY: The registry owns both the lookup row and its QN.
    unsafe {
        let ty = cbm_registry_lookup_type(native.registry, native_string(path));
        optional_string(cbm_ruby_lsp_type_qn(ty))
    }
}

#[derive(Clone, Default)]
enum ExprType {
    #[default]
    Unknown,
    Named(CString),
    Other,
}

#[derive(Default)]
struct Frame {
    class: Option<CString>,
    // Raw declaration spellings preserve the lexical boundary of A::B.
    nesting: Vec<u8>,
    singleton: bool,
    self_unknown: bool,
    block_depth: u32,
}

struct Caller<'file> {
    qn: CString,
    output_qn: OnceCell<Option<&'file CStr>>,
}

struct Resolver<'file> {
    native: &'file Native,
    source: &'file [u8],
    module_qn: Option<&'file CStr>,
    ancestry: Ancestry,
    frame: Frame,
    ivars: HashMap<CString, HashMap<Vec<u8>, Option<CString>>>,
    scopes: Vec<HashMap<Vec<u8>, ExprType>>,
    scope_base: usize,
    caller: Option<Caller<'file>>,
    lookup_steps: Cell<u64>,
}

fn before_nul(bytes: &[u8]) -> &[u8] {
    bytes.split(|&byte| byte == 0).next().unwrap_or_default()
}

fn c_string(bytes: impl Into<Vec<u8>>) -> CString {
    CString::new(bytes).expect("Ruby name contains no NUL")
}

fn join(prefix: &[u8], suffix: &[u8]) -> Vec<u8> {
    [prefix, b".", suffix].concat()
}

fn is_block(kind: &[u8]) -> bool {
    matches!(kind, b"block" | b"do_block" | b"lambda")
}

fn mixin_kind(method: &[u8]) -> Option<MixinKind> {
    match method {
        b"include" => Some(MixinKind::Include),
        b"prepend" => Some(MixinKind::Prepend),
        b"extend" => Some(MixinKind::Extend),
        _ => None,
    }
}

fn rebinds_self_name(method: &[u8]) -> bool {
    matches!(
        method,
        b"instance_eval"
            | b"instance_exec"
            | b"class_eval"
            | b"class_exec"
            | b"module_eval"
            | b"module_exec"
            | b"define_method"
    )
}

fn dynamic_dispatch(method: &[u8]) -> bool {
    rebinds_self_name(method)
        || matches!(
            method,
            b"send"
                | b"public_send"
                | b"__send__"
                | b"method_missing"
                | b"instance_variable_get"
                | b"instance_variable_set"
        )
}

fn body_macro(method: &[u8]) -> bool {
    mixin_kind(method).is_some()
        || matches!(
            method,
            b"require"
                | b"require_relative"
                | b"attr_accessor"
                | b"attr_reader"
                | b"attr_writer"
                | b"private"
                | b"public"
                | b"protected"
                | b"module_function"
                | b"alias_method"
                | b"loop"
                | b"lambda"
                | b"proc"
        )
}

fn ar_returns_model(method: &[u8]) -> bool {
    matches!(
        method,
        b"find"
            | b"find_by"
            | b"find_by!"
            | b"find_or_create_by"
            | b"find_or_initialize_by"
            | b"where"
            | b"all"
            | b"first"
            | b"last"
            | b"take"
            | b"create"
            | b"create!"
            | b"new"
            | b"order"
            | b"limit"
            | b"offset"
            | b"joins"
            | b"left_joins"
            | b"includes"
            | b"preload"
            | b"eager_load"
            | b"group"
            | b"having"
            | b"distinct"
            | b"none"
            | b"unscoped"
            | b"find_each"
    )
}

impl<'file> Resolver<'file> {
    fn text(&self, node: Node<'_>) -> &'file [u8] {
        before_nul(node.text(self.source).unwrap_or_default())
    }

    fn name(&self, node: Node<'_>, field: &CStr) -> Option<&'file [u8]> {
        node.field(field)
            .map(|n| self.text(n))
            .filter(|name| !name.is_empty())
    }

    fn constant_path(&self, mut node: Node<'_>) -> Option<CString> {
        if node.kind() == c"constant" {
            return Some(c_string(self.text(node)));
        }
        if node.kind() != c"scope_resolution" {
            return None;
        }

        // A::B::C nests to the left. Gather segments right to left so even
        // long constant paths only need one copy of the complete name.
        let mut segments = Vec::new();
        loop {
            let segment = match node.kind().to_bytes() {
                b"constant" => Some(node),
                b"scope_resolution" => node.field(c"name"),
                _ => None,
            };
            let Some(text) = segment
                .and_then(|n| n.text(self.source))
                .filter(|text| !text.is_empty())
            else {
                break;
            };
            segments.push(text);
            let Some(scope) = node.field(c"scope") else {
                break;
            };
            node = scope;
        }
        if segments.is_empty() {
            return None;
        }
        let mut path =
            Vec::with_capacity(segments.iter().map(|s| s.len() + 1).sum());
        for segment in segments.into_iter().rev() {
            if !path.is_empty() {
                path.push(b'.');
            }
            path.extend_from_slice(segment);
        }
        path.truncate(before_nul(&path).len());
        Some(c_string(path))
    }

    fn with_class(
        &mut self,
        node: Node<'_>,
        body: impl FnOnce(&mut Self, &CStr, &Frame),
    ) {
        let Some(name) = node.field(c"name") else {
            return;
        };
        let Some(path) = self.constant_path(name) else {
            return;
        };
        let raw = self.text(name);
        if raw.is_empty() {
            return;
        }
        let class = self.member_qn(raw);
        let nesting = if self.frame.nesting.is_empty() {
            raw.to_vec()
        } else {
            join(&self.frame.nesting, raw)
        };
        let saved = mem::replace(
            &mut self.frame,
            Frame {
                class: Some(class),
                nesting,
                ..Frame::default()
            },
        );
        body(self, &path, &saved);
        self.frame = saved;
    }

    fn member_qn(&self, name: &[u8]) -> CString {
        let owner = self.frame.class.as_deref().or(self.module_qn);
        c_string(
            owner.map_or_else(|| name.to_vec(), |qn| join(qn.to_bytes(), name)),
        )
    }

    fn constant(&self, path: &CStr) -> Option<&CStr> {
        if path.is_empty() {
            return None;
        }
        self.ancestry
            .constant(&self.frame.nesting, path)
            .or_else(|| builtin_qn(self.native, path))
    }

    // Pass 1 registers methods in declaration order, including duplicate
    // definitions. The native registry keeps its existing tie-breaking.
    fn collect(&mut self, node: Node<'_>, depth: u32) {
        if depth >= WALK_LIMIT {
            return;
        }
        match node.kind().to_bytes() {
            b"class" | b"module" => {
                self.with_class(node, |this, path, outer| {
                    let parent = node.field(c"superclass").and_then(|sup| {
                        sup.named_children().find_map(|n| this.constant_path(n))
                    });
                    if let Some(class) = this.frame.class.as_deref() {
                        this.ancestry.declare(
                            class,
                            &outer.nesting,
                            path,
                            parent.as_deref(),
                        );
                    }
                    if let Some(body) = node.field(c"body") {
                        this.collect(body, depth + 1);
                    }
                })
            }
            b"singleton_class" => {
                let saved = mem::replace(&mut self.frame.singleton, true);
                for child in node.named_children() {
                    self.collect(child, depth + 1);
                }
                self.frame.singleton = saved;
            }
            b"method" | b"singleton_method" => {
                if self.frame.block_depth == 0
                    && let Some(name) = self.name(node, c"name")
                {
                    let qn = self.member_qn(name);
                    let name = c_string(name);
                    let receiver = self.frame.class.as_deref().map(|qn| {
                        if self.frame.singleton
                            || node.kind() == c"singleton_method"
                        {
                            c_string(join(qn.to_bytes(), b"self"))
                        } else {
                            CString::from(qn)
                        }
                    });
                    // SAFETY: The registry is mutable during collection and
                    // copies all three strings into its own arena.
                    unsafe {
                        cbm_ruby_lsp_add_method(
                            self.native.registry,
                            native_string(&qn),
                            receiver
                                .as_deref()
                                .map_or(ptr::null(), native_string),
                            native_string(&name),
                        )
                    };
                }
            }
            kind => {
                if kind == b"call"
                    && self.frame.block_depth == 0
                    && let Some(mixin) =
                        self.name(node, c"method").and_then(mixin_kind)
                {
                    self.collect_mixins(node, mixin);
                    return;
                }
                let block = u32::from(is_block(kind));
                self.frame.block_depth += block;
                for child in node.indexed_children() {
                    self.collect(child, depth + 1);
                }
                self.frame.block_depth -= block;
            }
        }
    }

    fn collect_mixins(&mut self, call: Node<'_>, kind: MixinKind) {
        let Some(owner) = self.frame.class.as_deref() else {
            return;
        };
        if call
            .field(c"receiver")
            .is_some_and(|recv| recv.kind() != c"self")
        {
            return;
        }
        if let Some(args) = call.field(c"arguments") {
            for arg in args.named_children() {
                if let Some(path) = self.constant_path(arg) {
                    self.ancestry.mixin(owner, kind, &self.frame.nesting, &path);
                }
            }
        }
    }

    fn rebound_block<'tree>(&self, call: Node<'tree>) -> Option<Node<'tree>> {
        let block = call.field(c"block")?;
        let name = self.name(call, c"method")?;
        (rebinds_self_name(name)
            || (name == b"new"
                && call.field(c"receiver").is_some_and(|recv| {
                    recv.kind() == c"constant"
                        && matches!(self.text(recv), b"Class" | b"Module")
                })))
        .then_some(block)
    }

    // Pass 1.5 types ivars from constructor writes. Conflicts stay latched
    // across subsequent writes, including writes in other methods.
    fn collect_ivars(&mut self, node: Node<'_>, depth: u32) {
        if depth >= WALK_LIMIT {
            return;
        }
        let kind = node.kind().to_bytes();
        if matches!(kind, b"class" | b"module") {
            self.with_class(node, |this, _, _| {
                if let Some(body) = node.field(c"body") {
                    this.collect_ivars(body, depth + 1);
                }
            });
            return;
        }
        if self.frame.class.is_some()
            && matches!(kind, b"assignment" | b"operator_assignment")
            && let Some(left) = node.field(c"left")
        {
            if left.kind() == c"instance_variable" {
                if kind == b"assignment"
                    || self.name(node, c"operator") == Some(b"||=")
                {
                    let right = node.field(c"right");
                    if !right.is_some_and(|r| r.kind() == c"nil") {
                        let ty = right
                            .and_then(|r| self.static_constructor(r))
                            .map(CString::from);
                        self.record_ivar(left, ty);
                    }
                } else {
                    self.record_ivar(left, None);
                }
            } else if kind == b"assignment"
                && left.kind() == c"left_assignment_list"
            {
                self.assignment_names(
                    left,
                    c"instance_variable",
                    |this, name| this.record_ivar(name, None),
                );
            }
        }

        let skip = (kind == b"call")
            .then(|| self.rebound_block(node))
            .flatten();
        for child in node.indexed_children() {
            if !skip.is_some_and(|block| child.same_as(block)) {
                self.collect_ivars(child, depth + 1);
            }
        }
    }

    fn record_ivar(&mut self, node: Node<'_>, ty: Option<CString>) {
        let name = self.text(node);
        if let Some(class) = &self.frame.class
            && !name.is_empty()
        {
            self.ivars
                .entry(class.clone())
                .or_default()
                .entry(name.to_vec())
                .and_modify(|previous| {
                    if *previous != ty {
                        *previous = None;
                    }
                })
                .or_insert(ty);
        }
    }

    fn static_constructor(&self, expr: Node<'_>) -> Option<&CStr> {
        if expr.kind() != c"call" || self.name(expr, c"method") != Some(b"new") {
            return None;
        }
        let path = self.constant_path(expr.field(c"receiver")?)?;
        self.constant(&path)
    }

    fn resolve(&mut self, node: Node<'_>, depth: u32) {
        if depth >= WALK_LIMIT {
            return;
        }
        match node.kind().to_bytes() {
            b"class" | b"module" => self.with_class(node, |this, _, _| {
                this.with_scope(true, |this| {
                    if let Some(body) = node.field(c"body") {
                        this.resolve(body, depth + 1);
                    }
                });
            }),
            b"singleton_class" => {
                let saved = mem::replace(&mut self.frame.singleton, true);
                for child in node.named_children() {
                    self.resolve(child, depth + 1);
                }
                self.frame.singleton = saved;
            }
            b"method" | b"singleton_method" => self.resolve_method(node, depth),
            kind if is_block(kind) => {
                self.frame.block_depth += 1;
                self.with_scope(false, |this| {
                    if let Some(params) = node.field(c"parameters") {
                        this.bind_params(params);
                    }
                    for child in node.indexed_children() {
                        this.resolve(child, depth + 1);
                    }
                });
                self.frame.block_depth -= 1;
            }
            b"super" => self.resolve_super(node),
            kind => {
                let mut rebound_block = None;
                match kind {
                    b"assignment" | b"operator_assignment" => self.assign(node),
                    b"call" => {
                        if node
                            .field(c"method")
                            .is_some_and(|name| name.kind() == c"super")
                        {
                            self.resolve_super(node);
                        } else {
                            self.eval_call(node, 0, true);
                        }
                        rebound_block = self.rebound_block(node);
                    }
                    _ => {}
                }
                // Emit the outer call before its children, even when a
                // child's return type was probed to resolve the outer call.
                for child in node.indexed_children() {
                    let saved = self.frame.self_unknown;
                    self.frame.self_unknown |=
                        rebound_block.is_some_and(|block| child.same_as(block));
                    self.resolve(child, depth + 1);
                    self.frame.self_unknown = saved;
                }
            }
        }
    }

    fn resolve_method(&mut self, node: Node<'_>, depth: u32) {
        if self.frame.block_depth > 0 && self.frame.class.is_some() {
            return;
        }
        let previous_singleton = self.frame.singleton;
        let previous_self = self.frame.self_unknown;
        self.frame.singleton |= node.kind() == c"singleton_method";
        self.frame.self_unknown |= self.frame.block_depth > 0;
        let saved_caller = self.name(node, c"name").map(|name| {
            let caller = Caller {
                qn: self.member_qn(name),
                output_qn: OnceCell::new(),
            };
            self.caller.replace(caller)
        });
        self.with_scope(true, |this| {
            if let Some(params) = node.field(c"parameters") {
                this.bind_params(params);
            }
            if let Some(body) = node.field(c"body") {
                this.resolve(body, depth + 1);
            }
        });
        if let Some(caller) = saved_caller {
            self.caller = caller;
        }
        self.frame.singleton = previous_singleton;
        self.frame.self_unknown = previous_self;
    }

    fn with_scope(&mut self, gate: bool, body: impl FnOnce(&mut Self)) {
        let base = self.scope_base;
        if gate {
            self.scope_base = self.scopes.len();
        }
        self.scopes.push(HashMap::new());
        body(self);
        self.scopes.pop();
        self.scope_base = base;
    }

    fn bind_params(&mut self, params: Node<'_>) {
        match params.kind().to_bytes() {
            b"identifier" => {
                let name = self.text(params);
                if !name.is_empty() {
                    self.scopes
                        .last_mut()
                        .expect("active Ruby scope")
                        .insert(name.to_vec(), ExprType::Unknown);
                }
            }
            b"optional_parameter"
            | b"keyword_parameter"
            | b"splat_parameter"
            | b"hash_splat_parameter"
            | b"block_parameter" => {
                if let Some(name) = params.field(c"name") {
                    self.bind_params(name);
                }
            }
            b"method_parameters"
            | b"block_parameters"
            | b"lambda_parameters"
            | b"destructured_parameter" => {
                for child in params.named_children() {
                    self.bind_params(child);
                }
            }
            _ => {}
        }
    }

    fn assignment_names(
        &mut self,
        node: Node<'_>,
        kind: &CStr,
        mut observe: impl FnMut(&mut Self, Node<'_>),
    ) {
        // The C walker has no depth cap within destructured assignment
        // lists. Keep the full walk while storing pending nodes on the heap.
        let mut pending = vec![node];
        while let Some(node) = pending.pop() {
            if node.kind() == kind {
                observe(self, node);
            } else if matches!(
                node.kind().to_bytes(),
                b"left_assignment_list"
                    | b"destructured_left_assignment"
                    | b"rest_assignment"
            ) {
                let start = pending.len();
                pending.extend(node.named_children());
                pending[start..].reverse();
            }
        }
    }

    fn binding(&self, name: &[u8]) -> Option<&ExprType> {
        self.scopes[self.scope_base..]
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
    }

    fn set_binding(&mut self, name: &[u8], ty: ExprType) {
        // A block assignment updates an existing outer binding. A parameter
        // shadows it because bind_params writes directly to the inner frame.
        if let Some(binding) = self.scopes[self.scope_base..]
            .iter_mut()
            .rev()
            .find_map(|scope| scope.get_mut(name))
        {
            *binding = ty;
        } else {
            self.scopes
                .last_mut()
                .expect("active Ruby scope")
                .insert(name.to_vec(), ty);
        }
    }

    fn assign(&mut self, node: Node<'_>) {
        let (Some(left), Some(right)) =
            (node.field(c"left"), node.field(c"right"))
        else {
            return;
        };
        let simple = node.kind() == c"assignment";
        if simple && left.kind() == c"left_assignment_list" {
            self.assignment_names(left, c"identifier", |this, id| {
                let name = this.text(id);
                if !name.is_empty() {
                    this.set_binding(name, ExprType::Unknown);
                }
            });
            return;
        }
        let name = self.text(left);
        if left.kind() != c"identifier" || name.is_empty() {
            return;
        }
        let mut ty = ExprType::Unknown;
        if (simple || self.name(node, c"operator") == Some(b"||="))
            && let ExprType::Named(qn) = self.eval_expr(right, 0)
            && (simple || self.binding(name).is_none_or(|old| {
                matches!(old, ExprType::Named(old_qn) if *old_qn == qn)
            }))
        {
            ty = ExprType::Named(qn);
        }
        self.set_binding(name, ty);
    }

    fn eval_expr(&self, node: Node<'_>, depth: u32) -> ExprType {
        if depth >= EVAL_LIMIT {
            return ExprType::Unknown;
        }
        let child_depth = depth + 1;
        let qn = match node.kind().to_bytes() {
            b"identifier" => {
                return self
                    .binding(self.text(node))
                    .cloned()
                    .unwrap_or_default();
            }
            b"instance_variable" => self
                .frame
                .class
                .as_ref()
                .and_then(|class| self.ivars.get(class))
                .and_then(|ivars| ivars.get(self.text(node)))
                .and_then(Option::as_deref),
            b"self" if !self.frame.singleton && !self.frame.self_unknown => {
                self.frame.class.as_deref()
            }
            b"call" => return self.eval_call(node, child_depth, false),
            b"assignment" => {
                let right = node.field(c"right");
                return right.map_or(ExprType::Unknown, |right| {
                    self.eval_expr(right, child_depth)
                });
            }
            b"begin" | b"parenthesized_statements" => {
                return node
                    .named_children()
                    .filter(|child| child.kind() != c"comment")
                    .last()
                    .map_or(ExprType::Unknown, |last| {
                        self.eval_expr(last, child_depth)
                    });
            }
            b"string" | b"string_content" | b"heredoc_body"
            | b"chained_string" => Some(c"String"),
            b"array" | b"string_array" | b"symbol_array" => Some(c"Array"),
            b"hash" => Some(c"Hash"),
            b"integer" => Some(c"Integer"),
            b"float" => Some(c"Float"),
            b"simple_symbol" | b"delimited_symbol" => Some(c"Symbol"),
            b"regex" => Some(c"Regexp"),
            _ => None,
        };
        qn.map_or(ExprType::Unknown, |qn| ExprType::Named(qn.into()))
    }

    fn find_method(
        &self,
        qn: &CStr,
        name: &CStr,
        singleton: bool,
        search: Search,
    ) -> Lookup<*const RegisteredFunc> {
        let side = if singleton {
            Side::Singleton
        } else {
            Side::Instance
        };
        let name = native_string(name);
        let (method, steps) = self.ancestry.lookup(
            qn,
            side,
            search,
            self.native.lookup_limit,
            |key| {
                // SAFETY: The registry is finalized and both C strings are live.
                let method = unsafe {
                    cbm_registry_lookup_method(
                        self.native.registry,
                        native_string(key),
                        name,
                    )
                };
                (!method.is_null()).then_some(method)
            },
        );
        self.lookup_steps.set(self.lookup_steps.get() + steps);
        method
    }

    fn local_function(&self, name: &CStr) -> Lookup<*const RegisteredFunc> {
        let module = self.module_qn.map_or(ptr::null(), CStr::as_ptr);
        let name = native_string(name);
        // SAFETY: Both lookups borrow the finalized per-file registry.
        let mut target = unsafe {
            cbm_registry_lookup_symbol(self.native.registry, module, name)
        };
        if target.is_null() {
            target =
                unsafe { cbm_registry_lookup_func(self.native.registry, name) };
        }
        if target.is_null() {
            Lookup::Miss
        } else {
            Lookup::Hit(target)
        }
    }

    fn eval_call(&self, call: Node<'_>, depth: u32, emit: bool) -> ExprType {
        let Some(method) = call.field(c"method") else {
            return ExprType::Unknown;
        };
        let name = self.text(method);
        if method.kind() == c"super" || name.is_empty() || dynamic_dispatch(name)
        {
            return ExprType::Unknown;
        }
        let method = c_string(name);
        let Some(recv) = call.field(c"receiver") else {
            if body_macro(name) || self.frame.self_unknown {
                return ExprType::Unknown;
            }
            if let Some(class) = self.frame.class.as_deref() {
                let target = self.find_method(
                    class,
                    &method,
                    self.frame.singleton,
                    Search::SelfDispatch,
                );
                if !matches!(target, Lookup::Miss) {
                    return self.method_type(
                        target,
                        c"ruby_self_dispatch",
                        HIGH_CONFIDENCE,
                        call,
                        emit,
                    );
                }
            }
            return self.method_type(
                self.local_function(&method),
                c"ruby_function_local",
                HIGH_CONFIDENCE,
                call,
                emit,
            );
        };

        match recv.kind().to_bytes() {
            b"self" if !self.frame.self_unknown => {
                let Some(class) = self.frame.class.as_deref() else {
                    return ExprType::Unknown;
                };
                let target = self.find_method(
                    class,
                    &method,
                    self.frame.singleton,
                    Search::SelfDispatch,
                );
                self.method_type(
                    target,
                    c"ruby_self_dispatch",
                    HIGH_CONFIDENCE,
                    call,
                    emit,
                )
            }
            b"self" => ExprType::Unknown,
            b"constant" | b"scope_resolution" => {
                let path = self.constant_path(recv);
                let Some(class) =
                    path.as_deref().and_then(|path| self.constant(path))
                else {
                    return ExprType::Unknown;
                };
                if name == b"new" {
                    if emit {
                        self.emit(
                            class,
                            true,
                            c"ruby_constructor",
                            HIGH_CONFIDENCE,
                            call,
                        );
                    }
                    return ExprType::Named(class.into());
                }
                let target =
                    self.find_method(class, &method, true, Search::Receiver);
                let ty = self.method_type(
                    target,
                    c"ruby_class_method",
                    HIGH_CONFIDENCE,
                    call,
                    emit,
                );
                self.model_type(ty, class, name)
            }
            kind => {
                let ExprType::Named(qn) = self.eval_expr(recv, depth) else {
                    return ExprType::Unknown;
                };
                let strategy = match kind {
                    b"instance_variable" => c"ruby_ivar_method",
                    b"call" => c"ruby_method_chained",
                    _ => c"ruby_method_typed",
                };
                let target =
                    self.find_method(&qn, &method, false, Search::Receiver);
                let ty = self.method_type(
                    target,
                    strategy,
                    TYPED_CONFIDENCE,
                    call,
                    emit,
                );
                self.model_type(ty, &qn, name)
            }
        }
    }

    fn model_type(
        &self,
        ty: ExprType,
        receiver: &CStr,
        name: &[u8],
    ) -> ExprType {
        if matches!(ty, ExprType::Unknown)
            && ar_returns_model(name)
            && self
                .ancestry
                .is_ar_model(receiver, self.native.lookup_limit)
        {
            return ExprType::Named(receiver.into());
        }
        ty
    }

    fn method_type(
        &self,
        target: Lookup<*const RegisteredFunc>,
        strategy: &'static CStr,
        confidence: f32,
        site: Node<'_>,
        emit: bool,
    ) -> ExprType {
        let Lookup::Hit(target) = target else {
            return ExprType::Unknown;
        };
        // SAFETY: The target and its strings belong to the live registry.
        let view = unsafe { cbm_ruby_lsp_method_view(target) };
        if emit && let Some(qn) = unsafe { optional_string(view.qn) } {
            self.emit(qn, false, strategy, confidence, site);
        }
        if let Some(qn) = unsafe { optional_string(view.return_qn) } {
            ExprType::Named(qn.into())
        } else if view.return_known {
            ExprType::Other
        } else {
            ExprType::Unknown
        }
    }

    fn resolve_super(&self, site: Node<'_>) {
        if self.frame.self_unknown {
            return;
        }
        if let (Some(class), Some(caller)) =
            (self.frame.class.as_deref(), self.caller.as_ref())
        {
            let name = c_string(
                caller
                    .qn
                    .to_bytes()
                    .rsplit(|&byte| byte == b'.')
                    .next()
                    .unwrap_or_default(),
            );
            let target = self.find_method(
                class,
                &name,
                self.frame.singleton,
                Search::Super,
            );
            self.method_type(
                target,
                c"ruby_method_super",
                HIGH_CONFIDENCE,
                site,
                true,
            );
        }
    }

    fn emit(
        &self,
        callee: &CStr,
        copy_callee: bool,
        strategy: &'static CStr,
        confidence: f32,
        site: Node<'_>,
    ) {
        if let (Some(caller), Some(module)) =
            (self.caller.as_ref(), self.module_qn)
            && !module.is_empty()
            && let Some(project) =
                module.to_bytes().split(|&byte| byte == b'.').next()
            && callee
                .to_bytes()
                .strip_prefix(project)
                .is_some_and(|suffix| suffix.starts_with(b"."))
        {
            let caller_qn = caller.output_qn.get_or_init(|| {
                // SAFETY: The output arena keeps the copy through result use.
                unsafe {
                    optional_string(cbm_arena_strdup(
                        self.native.arena,
                        native_string(&caller.qn),
                    ))
                }
            });
            let Some(caller_qn) = caller_qn else {
                return;
            };
            let range = site.range();
            // SAFETY: Caller and registry QNs outlive the emitted row.
            // Constructor QNs borrow the Rust ancestry and must be copied.
            unsafe {
                let callee = if copy_callee {
                    cbm_arena_strdup(self.native.arena, native_string(callee))
                        .cast_const()
                } else {
                    callee.as_ptr()
                };
                cbm_ruby_lsp_emit(
                    self.native,
                    caller_qn.as_ptr(),
                    callee,
                    strategy.as_ptr(),
                    confidence,
                    range.start as u32,
                    range.end as u32,
                )
            };
        }
    }
}

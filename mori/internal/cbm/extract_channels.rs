//! Extract channel participation from Mori's pinned Tree-sitter trees.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::{ptr, slice};

use crate::ffi_output;
use crate::lang_specs::lang;
use crate::native_tree::{BorrowedNode, RawNode, TreeCursor};
use crate::native_type_registry::{Arena, cbm_arena_alloc};

type Node<'tree> = BorrowedNode<'tree>;
type Constant<'source> = (&'source [u8], &'source [u8]);
const CONSTANT_CAP: usize = 256;
const STACK_CAP: usize = 4096;

type ChannelSink = unsafe extern "C" fn(
    context: *mut c_void,
    name: *const u8,
    name_len: usize,
    transport: *const c_char,
    function: *const u8,
    function_len: usize,
    direction: c_int,
);

#[repr(i32)]
#[derive(Clone, Copy)]
enum Direction {
    Emit,
    Listen,
}
use Direction::{Emit, Listen};

struct Channel<'source> {
    name: &'source [u8],
    transport: &'static CStr,
    direction: Direction,
}

struct NodeStack<'tree> {
    arena: *mut Arena,
    items: *mut Node<'tree>,
    count: usize,
    capacity: usize,
}

impl<'tree> NodeStack<'tree> {
    fn new(arena: *mut Arena) -> Self {
        let mut stack = Self {
            arena,
            items: ptr::null_mut(),
            count: 0,
            capacity: 0,
        };
        stack.grow(STACK_CAP);
        stack
    }

    fn grow(&mut self, capacity: usize) {
        let Some(bytes) = capacity.checked_mul(size_of::<Node<'tree>>()) else {
            return;
        };
        // SAFETY: C lends the traversal arena for this walk.
        let items =
            unsafe { cbm_arena_alloc(self.arena, bytes) }.cast::<Node<'tree>>();
        if !items.is_null() {
            if self.count != 0 {
                // SAFETY: The old allocation holds count nodes. The new allocation is larger.
                unsafe {
                    ptr::copy_nonoverlapping(self.items, items, self.count)
                };
            }
            self.items = items;
            self.capacity = capacity;
        }
    }

    fn push(&mut self, node: Node<'tree>) {
        if self.count == self.capacity {
            self.grow(self.capacity.saturating_mul(2).max(512));
        }
        if self.count < self.capacity {
            // SAFETY: The slot is inside the current scratch allocation.
            unsafe { self.items.add(self.count).write(node) };
            self.count += 1;
        }
    }

    fn pop(&mut self) -> Option<Node<'tree>> {
        if self.count == 0 {
            return None;
        }
        self.count -= 1;
        // SAFETY: Every live slot was initialized by push.
        Some(unsafe { self.items.add(self.count).read() })
    }

    fn push_children(&mut self, node: Node<'tree>, cursor: &mut TreeCursor) {
        let base = self.count;
        // SAFETY: The stack and cursor belong to the same live tree.
        for child in unsafe { node.children_with(cursor) } {
            self.push(child);
        }
        if self.count > base {
            // SAFETY: The appended range consists only of initialized nodes.
            unsafe {
                slice::from_raw_parts_mut(
                    self.items.add(base),
                    self.count - base,
                )
            }
            .reverse();
        }
    }
}

fn walk(
    root: Node<'_>,
    scratch: *mut Arena,
    mut visit: impl FnMut(Node<'_>) -> bool,
) {
    let mut stack = NodeStack::new(scratch);
    // SAFETY: The borrowed root keeps the cursor's tree live during the walk.
    let mut cursor = unsafe { TreeCursor::new(*root.as_raw()) };
    stack.push(root);
    while let Some(node) = stack.pop() {
        if !visit(node) {
            break;
        }
        stack.push_children(node, &mut cursor);
    }
}

fn text<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    let text = node.text(source)?;
    if text.is_empty() {
        return None;
    }
    // The C extractor treats node text as a NUL-terminated C string.
    Some(text.split(|&byte| byte == 0).next().unwrap_or_default())
}

fn field_text<'source>(
    node: Node<'_>,
    field: &CStr,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    text(node.field(field)?, source)
}

fn unquote(text: &[u8]) -> Option<&[u8]> {
    match text {
        [open @ (b'"' | b'\'' | b'\x60'), content @ .., close]
            if open == close =>
        {
            Some(content)
        }
        _ => None,
    }
}

fn literal<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    match node.kind().to_bytes() {
        b"string"
        | b"string_literal"
        | b"interpreted_string_literal"
        | b"raw_string_literal"
        | b"string_content" => unquote(text(node, source)?),
        _ => None,
    }
}

fn child_literal<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    node.named_children()
        .find_map(|child| literal(child, source))
}

fn argument_literal<'source>(
    node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    literal(node, source).or_else(|| child_literal(node, source))
}

fn channel_argument<'source>(
    call: Node<'_>,
    source: &'source [u8],
    constants: &[Constant<'source>],
) -> Option<&'source [u8]> {
    let arg = call.field(c"arguments")?.named_children().next()?;
    argument_literal(arg, source).or_else(|| {
        let name = text(arg, source)?;
        if arg.kind() != c"identifier" {
            return None;
        }
        constants
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    })
}

fn string_constant<'source>(
    node: Node<'_>,
    source: &'source [u8],
    python: bool,
) -> Option<Constant<'source>> {
    let (name, value) = match node.kind().to_bytes() {
        b"assignment" if python => (node.field(c"left")?, node.field(c"right")?),
        b"variable_declarator" if !python => {
            (node.field(c"name")?, node.field(c"value")?)
        }
        _ => return None,
    };
    if name.kind() != c"identifier" {
        return None;
    }
    let value = match value.kind().to_bytes() {
        b"string" if python => argument_literal(value, source)?,
        b"string" | b"string_literal" if !python => {
            unquote(text(value, source)?)?
        }
        _ => return None,
    };
    Some((text(name, source)?, value))
}

fn enclosing_function<'source>(
    mut node: Node<'_>,
    source: &'source [u8],
) -> Option<&'source [u8]> {
    while let Some(parent) = node.parent() {
        node = parent;
        if matches!(
            node.kind().to_bytes(),
            b"function_declaration"
                | b"method_definition"
                | b"arrow_function"
                | b"function_expression"
                | b"function"
                | b"method_signature"
                | b"function_definition"
                | b"method_declaration"
                | b"function_item"
                | b"def"
        ) {
            return field_text(node, c"name", source)
                .filter(|name| !name.is_empty());
        }
    }
    None
}

fn tail(receiver: &[u8]) -> &[u8] {
    receiver
        .rsplit(|&byte| byte == b'.')
        .next()
        .unwrap_or_default()
}

fn contains(text: &[u8], pattern: &[u8]) -> bool {
    text.windows(pattern.len()).any(|part| part == pattern)
}

fn js_channel<'source>(
    call: Node<'_>,
    source: &'source [u8],
    constants: &[Constant<'source>],
) -> Option<Channel<'source>> {
    let function = call.field(c"function")?;
    if function.kind() != c"member_expression" {
        return None;
    }
    let object = field_text(function, c"object", source)?;
    let method = field_text(function, c"property", source)?;
    let transport = match tail(object) {
        b"socket" | b"io" | b"ws" | b"client" | b"server" => c"socketio",
        b"emitter" | b"eventEmitter" | b"events" | b"bus" | b"eventBus"
        | b"pubsub" => c"event_emitter",
        b"producer" | b"consumer" => c"kafka",
        b"channel" if object == b"channel" => c"rabbitmq",
        _ => return None,
    };
    let direction = match (transport.to_bytes(), method) {
        (b"kafka", b"send" | b"sendBatch") => Emit,
        (b"kafka", b"subscribe" | b"run") => Listen,
        (b"rabbitmq", b"publish" | b"sendToQueue") => Emit,
        (b"rabbitmq", b"consume" | b"assertQueue") => Listen,
        (b"socketio" | b"event_emitter", b"emit") => Emit,
        (b"socketio" | b"event_emitter", b"on" | b"addListener" | b"once") => {
            Listen
        }
        _ => return None,
    };
    Some(Channel {
        name: channel_argument(call, source, constants)?,
        transport,
        direction,
    })
}

static PY_METHODS: &[(Option<&CStr>, &[u8], Direction)] = &[
    (Some(c"kafka"), b"send", Emit),
    (Some(c"kafka"), b"produce", Emit),
    (Some(c"kafka"), b"subscribe", Listen),
    (Some(c"kafka"), b"poll", Listen),
    (Some(c"django_channels"), b"send", Emit),
    (Some(c"django_channels"), b"group_send", Emit),
    (Some(c"django_channels"), b"receive", Listen),
    (Some(c"django_channels"), b"group_add", Listen),
    (Some(c"websocket"), b"send", Emit),
    (Some(c"websocket"), b"send_text", Emit),
    (Some(c"websocket"), b"send_json", Emit),
    (Some(c"websocket"), b"send_bytes", Emit),
    (Some(c"websocket"), b"receive", Listen),
    (Some(c"websocket"), b"receive_text", Listen),
    (Some(c"websocket"), b"receive_json", Listen),
    (Some(c"websocket"), b"receive_bytes", Listen),
    (None, b"emit", Emit),
    (None, b"send", Emit),
    (None, b"on", Listen),
];

fn python_channel<'source>(
    node: Node<'_>,
    source: &'source [u8],
    constants: &[Constant<'source>],
) -> Option<Channel<'source>> {
    let decorator = node.kind() == c"decorator";
    let call = if decorator {
        node.named_children().next()?
    } else {
        node
    };
    if call.kind() != c"call" {
        return None;
    }
    let function = call.field(c"function")?;
    if function.kind() != c"attribute" {
        return None;
    }
    let method = field_text(function, c"attribute", source)?;
    let transport = match tail(field_text(function, c"object", source)?) {
        b"sio" | b"socketio" | b"socket" => c"socketio",
        b"channel_layer" => c"django_channels",
        b"websocket" | b"ws" => c"websocket",
        b"producer" | b"consumer" => c"kafka",
        _ => return None,
    };
    let direction = if decorator {
        if method != b"on" {
            return None;
        }
        Listen
    } else {
        PY_METHODS.iter().find_map(|&(expected, key, direction)| {
            (key == method
                && expected.is_none_or(|expected| transport == expected))
            .then_some(direction)
        })?
    };
    Some(Channel {
        name: channel_argument(call, source, constants)?,
        transport,
        direction,
    })
}

fn websocket(function: Option<&[u8]>, direction: Direction) -> Channel<'_> {
    Channel {
        name: function.unwrap_or(b"(websocket)"),
        transport: c"websocket",
        direction,
    }
}

fn websocket_direction(
    call: Node<'_>,
    source: &[u8],
    rust: bool,
) -> Option<Direction> {
    let function = call.field(c"function")?;
    let (kind, field) = if rust {
        (c"field_expression", c"value")
    } else {
        (c"selector_expression", c"operand")
    };
    if function.kind() != kind {
        return None;
    }
    let receiver = tail(field_text(function, field, source)?);
    let method = field_text(function, c"field", source)?;
    if rust {
        if !matches!(
            receiver,
            b"sink"
                | b"ws_sender"
                | b"writer"
                | b"write"
                | b"stream"
                | b"ws_receiver"
                | b"reader"
                | b"read"
                | b"ws_stream"
                | b"ws"
        ) {
            return None;
        }
        match method {
            b"send" | b"send_all" | b"feed" => Some(Emit),
            b"next" | b"try_next" => Some(Listen),
            _ => None,
        }
    } else {
        if !matches!(
            receiver,
            b"conn" | b"wsConn" | b"ws" | b"c" | b"Conn" | b"connection"
        ) {
            return None;
        }
        match method {
            b"WriteMessage" | b"WriteJSON" | b"Write" => Some(Emit),
            b"ReadMessage" | b"ReadJSON" | b"Read" => Some(Listen),
            _ => None,
        }
    }
}

fn java_channel<'source>(
    node: Node<'_>,
    source: &'source [u8],
    owner: impl FnOnce() -> Option<&'source [u8]>,
) -> Option<Channel<'source>> {
    let name = field_text(node, c"name", source)?;
    match (node.kind().to_bytes(), name) {
        (b"method_invocation", b"convertAndSend" | b"convertAndSendToUser") => {
            Some(Channel {
                name: channel_argument(node, source, &[])?,
                transport: c"spring_websocket",
                direction: Emit,
            })
        }
        (b"method_invocation", b"sendText" | b"sendObject" | b"sendBinary") => {
            Some(websocket(owner(), Emit))
        }
        (
            b"marker_annotation" | b"annotation",
            b"OnMessage" | b"OnOpen" | b"OnClose",
        ) => Some(websocket(owner(), Listen)),
        (b"marker_annotation" | b"annotation", b"MessageMapping") => {
            Some(Channel {
                name: channel_argument(node, source, &[])
                    .unwrap_or(b"(spring_ws)"),
                transport: c"spring_websocket",
                direction: Listen,
            })
        }
        (b"marker_annotation" | b"annotation", b"ServerEndpoint") => {
            Some(Channel {
                name: channel_argument(node, source, &[])?,
                transport: c"websocket",
                direction: Listen,
            })
        }
        _ => None,
    }
}

fn csharp_channel<'source>(
    call: Node<'_>,
    source: &'source [u8],
) -> Option<Channel<'source>> {
    let function = call.field(c"function")?;
    if function.kind() != c"member_access_expression" {
        return None;
    }
    let direction = match field_text(function, c"name", source)? {
        b"SendAsync" | b"SendCoreAsync" => {
            let full = text(function, source)?;
            if !contains(full, b"Clients") && !contains(full, b"clients") {
                return None;
            }
            Emit
        }
        b"On" => Listen,
        _ => return None,
    };
    Some(Channel {
        name: channel_argument(call, source, &[])?,
        transport: c"signalr",
        direction,
    })
}

fn ruby_channel<'source>(
    call: Node<'_>,
    source: &'source [u8],
) -> Option<Channel<'source>> {
    let direction = match field_text(call, c"method", source)? {
        b"broadcast" => Emit,
        b"stream_from" | b"stream_for" => Listen,
        _ => return None,
    };
    Some(Channel {
        name: channel_argument(call, source, &[])?,
        transport: c"actioncable",
        direction,
    })
}

fn elixir_args(call: Node<'_>) -> Option<Node<'_>> {
    call.field(c"arguments").or_else(|| call.children().nth(1))
}

fn elixir_handle_in<'source>(
    call: Node<'_>,
    source: &'source [u8],
) -> Option<Channel<'source>> {
    let mut head = elixir_args(call)?.named_children().next()?;
    if head.kind() == c"binary_operator"
        && field_text(head, c"operator", source) == Some(b"when")
        && let Some(left) = head.field(c"left")
    {
        head = left;
    }
    if head.kind() != c"call" {
        return None;
    }
    let name = head.children().next()?;
    if name.kind() != c"identifier" || text(name, source) != Some(b"handle_in") {
        return None;
    }
    let param = elixir_args(head)?.named_children().next()?;
    Some(Channel {
        name: argument_literal(param, source)?,
        transport: c"phoenix_channel",
        direction: Listen,
    })
}

fn elixir_channel<'source>(
    call: Node<'_>,
    source: &'source [u8],
) -> Option<Channel<'source>> {
    let target = call.field(c"target").or_else(|| call.children().next())?;
    let target = text(target, source)?;
    if matches!(target, b"def" | b"defp" | b"defmacro" | b"defmacrop") {
        return elixir_handle_in(call, source);
    }
    let (transport, direction) = if contains(target, b"PubSub.broadcast")
        || contains(target, b"PubSub.local_broadcast")
    {
        (c"phoenix_pubsub", Emit)
    } else if contains(target, b"PubSub.subscribe") {
        (c"phoenix_pubsub", Listen)
    } else if matches!(target, b"push" | b"broadcast" | b"broadcast!") {
        (c"phoenix_channel", Emit)
    } else {
        return None;
    };
    let second = elixir_args(call)?.named_children().nth(1)?;
    Some(Channel {
        name: argument_literal(second, source)?,
        transport,
        direction,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn mori_extract_channels(
    root: RawNode,
    source: *const u8,
    source_len: usize,
    language: c_int,
    scratch: *mut Arena,
    context: *mut c_void,
    sink: ChannelSink,
) {
    let js = matches!(
        language,
        lang::JAVASCRIPT | lang::TYPESCRIPT | lang::TSX | lang::ARKTS
    );
    if root.is_null()
        || !js
            && !matches!(
                language,
                lang::PYTHON
                    | lang::GO
                    | lang::JAVA
                    | lang::KOTLIN
                    | lang::CSHARP
                    | lang::RUBY
                    | lang::ELIXIR
                    | lang::RUST
            )
    {
        return;
    }
    // SAFETY: C lends the live root and the source buffer from that tree.
    let source = unsafe { slice::from_raw_parts(source, source_len) };
    let root = unsafe { BorrowedNode::from_root(&root) };
    let mut constant_rows = [(&[][..], &[][..]); CONSTANT_CAP];
    let mut count = 0;
    if js || language == lang::PYTHON {
        walk(root, scratch, |node| {
            if let Some(row) = string_constant(node, source, !js) {
                constant_rows[count] = row;
                count += 1;
            }
            count < CONSTANT_CAP
        });
    }
    let constants = &constant_rows[..count];
    walk(root, scratch, |node| {
        let kind = node.kind();
        let mut owner = None;
        let channel = match language {
            _ if js && kind == c"call_expression" => {
                js_channel(node, source, constants)
            }
            lang::PYTHON if kind == c"call" || kind == c"decorator" => {
                python_channel(node, source, constants)
            }
            lang::GO | lang::RUST if kind == c"call_expression" => {
                websocket_direction(node, source, language == lang::RUST).map(
                    |direction| {
                        owner = enclosing_function(node, source);
                        websocket(owner, direction)
                    },
                )
            }
            lang::JAVA | lang::KOTLIN
                if matches!(
                    kind.to_bytes(),
                    b"method_invocation" | b"annotation" | b"marker_annotation"
                ) =>
            {
                java_channel(node, source, || {
                    owner = enclosing_function(node, source);
                    owner
                })
            }
            lang::CSHARP if kind == c"invocation_expression" => {
                csharp_channel(node, source)
            }
            lang::RUBY if kind == c"call" => ruby_channel(node, source),
            lang::ELIXIR if kind == c"call" => elixir_channel(node, source),
            _ => None,
        };
        if let Some(channel) = channel {
            let transport = ffi_output::c_str(channel.transport);
            let (function, function_len) = owner
                .or_else(|| enclosing_function(node, source))
                .map_or((ptr::null(), 0), |name| (name.as_ptr(), name.len()));
            ffi_output::bytes(channel.name);
            // SAFETY: The sink borrows the slices for this call and copies its output.
            unsafe {
                sink(
                    context,
                    channel.name.as_ptr(),
                    channel.name.len(),
                    transport,
                    function,
                    function_len,
                    channel.direction as c_int,
                )
            };
        }
        true
    });
}

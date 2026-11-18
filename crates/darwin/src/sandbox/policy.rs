//! Evaluation and immutable decisions for the verified SBPL surface.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use super::sbpl::{self, Atom, Expr, Span};

/// Operation indexes in the macOS 15 compiler's 192-entry operation table.
pub mod operation {
    pub const FILE: u16 = 10;
    pub const FILE_IOCTL: u16 = 13;
    pub const FILE_MAP_EXECUTABLE: u16 = 17;
    pub const FILE_READ: u16 = 21;
    pub const FILE_READ_DATA: u16 = 22;
    pub const FILE_READ_METADATA: u16 = 23;
    pub const FILE_READ_XATTR: u16 = 24;
    pub const FILE_WRITE: u16 = 29;
    pub const FILE_WRITE_CREATE: u16 = 31;
    pub const FILE_WRITE_DATA: u16 = 32;
    pub const FILE_WRITE_FLAGS: u16 = 34;
    pub const FILE_WRITE_MODE: u16 = 35;
    pub const FILE_WRITE_OWNER: u16 = 36;
    pub const FILE_WRITE_TIMES: u16 = 38;
    pub const FILE_WRITE_UNLINK: u16 = 39;
    pub const FILE_WRITE_XATTR: u16 = 40;
    pub const IPC_POSIX_SHM: u16 = 74;
    pub const IPC_POSIX_SHM_READ_DATA: u16 = 75;
    pub const IPC_POSIX_SHM_WRITE_CREATE: u16 = 77;
    pub const IPC_POSIX_SHM_WRITE_DATA: u16 = 78;
    pub const IPC_POSIX_SHM_WRITE_UNLINK: u16 = 79;
    pub const IOKIT_OPEN_USER_CLIENT: u16 = 63;
    pub const MACH_LOOKUP: u16 = 95;
    pub const NETWORK_INBOUND: u16 = 110;
    pub const NETWORK_BIND: u16 = 111;
    pub const NETWORK_OUTBOUND: u16 = 112;
    pub const PROCESS_EXEC: u16 = 120;
    pub const PROCESS_EXEC_INTERPRETER: u16 = 121;
    pub const SIGNAL: u16 = 147;
    pub const SYSCTL_READ: u16 = 157;
    pub const SYSCTL_WRITE: u16 = 158;
    pub const SYSTEM_SOCKET: u16 = 183;
}

const OPERATION_COUNT: usize = 192;
const EVALUATION_LIMIT: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny { no_log: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VnodeType {
    RegularFile,
    CharacterDevice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Local(Protocol),
    Remote(Protocol),
}

/// The typed inputs one operation makes available to policy filters.
#[derive(Clone, Copy, Debug, Default)]
pub struct PolicyQuery<'a> {
    operation: u16,
    text: Option<&'a str>,
    vnode: Option<VnodeType>,
    endpoint: Option<Endpoint>,
    socket_domain: Option<i32>,
    socket_protocol: Option<i32>,
    target_self: bool,
}

impl<'a> PolicyQuery<'a> {
    pub fn new(operation: u16) -> Self {
        Self {
            operation,
            ..Self::default()
        }
    }

    pub fn text(mut self, text: &'a str) -> Self {
        self.text = Some(text);
        self
    }

    pub fn vnode(mut self, vnode: VnodeType) -> Self {
        self.vnode = Some(vnode);
        self
    }

    pub fn endpoint(mut self, endpoint: Endpoint) -> Self {
        self.endpoint = Some(endpoint);
        self
    }

    pub fn socket(mut self, domain: i32, protocol: i32) -> Self {
        self.socket_domain = Some(domain);
        self.socket_protocol = Some(protocol);
        self
    }

    pub fn target_self(mut self) -> Self {
        self.target_self = true;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OperationSet([u64; 3]);

impl OperationSet {
    fn insert(&mut self, operation: u16) {
        let operation = usize::from(operation);
        self.0[operation / 64] |= 1_u64 << (operation % 64);
    }

    fn extend(&mut self, operations: &[u16]) {
        for &operation in operations {
            self.insert(operation);
        }
    }

    fn union(&mut self, other: Self) {
        for (to, from) in self.0.iter_mut().zip(other.0) {
            *to |= from;
        }
    }

    fn contains(self, operation: u16) -> bool {
        let operation = usize::from(operation);
        operation < OPERATION_COUNT && self.0[operation / 64] & (1_u64 << (operation % 64)) != 0
    }
}

#[derive(Clone, Debug)]
enum Filter {
    Any,
    Path(String),
    Subpath(String),
    Prefix(String),
    Regex(Arc<crate::matchers::CompiledRegex>),
    Vnode(VnodeType),
    Name(String),
    Endpoint(Endpoint),
    SocketDomain(i32),
    SocketProtocol(i32),
    TargetSelf,
    Extension,
    All(Vec<Filter>),
}

impl Filter {
    fn matches(&self, query: &PolicyQuery<'_>) -> bool {
        match self {
            Self::Any => true,
            Self::Path(path) | Self::Name(path) => query.text == Some(path),
            Self::Subpath(path) => query.text.is_some_and(|candidate| {
                candidate == path
                    || path == "/" && candidate.starts_with('/')
                    || candidate
                        .strip_prefix(path)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }),
            Self::Prefix(prefix) => query.text.is_some_and(|value| value.starts_with(prefix)),
            Self::Regex(compiled) => query
                .text
                .is_some_and(|value| compiled.is_match(value.as_bytes())),
            Self::Vnode(kind) => query.vnode == Some(*kind),
            Self::Endpoint(endpoint) => query.endpoint == Some(*endpoint),
            Self::SocketDomain(domain) => query.socket_domain == Some(*domain),
            Self::SocketProtocol(protocol) => query.socket_protocol == Some(*protocol),
            Self::TargetSelf => query.target_self,
            // Extension handles are a later public API surface. A source may
            // contain them in an uncalled function, but an active extension
            // filter cannot grant access until token consumption is owned.
            Self::Extension => false,
            Self::All(filters) => filters.iter().all(|filter| filter.matches(query)),
        }
    }
}

#[derive(Clone, Debug)]
struct Rule {
    operations: OperationSet,
    filter: Filter,
}

#[derive(Clone, Debug)]
struct Policy {
    version: u8,
    default: Decision,
    rules: Vec<Rule>,
    debug_denials: bool,
}

/// A compiled policy. Construction is separate from irreversible application.
#[derive(Clone, Debug)]
pub struct CompiledPolicy(Policy);

impl CompiledPolicy {
    pub fn version(&self) -> u8 {
        self.0.version
    }

    pub fn rule_count(&self) -> usize {
        self.0.rules.len()
    }

    pub fn debug_denials(&self) -> bool {
        self.0.debug_denials
    }

    pub fn decide(&self, query: PolicyQuery<'_>) -> Decision {
        if self
            .0
            .rules
            .iter()
            .any(|rule| rule.operations.contains(query.operation) && rule.filter.matches(&query))
        {
            Decision::Allow
        } else {
            self.0.default
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    message: String,
    line: usize,
    column: usize,
}

impl CompileError {
    fn at(span: Span, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: span.line,
            column: span.column,
        }
    }

    fn global(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            line: 1,
            column: 1,
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn line(&self) -> usize {
        self.line
    }

    pub fn column(&self) -> usize {
        self.column
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} at line {}, column {}",
            self.message, self.line, self.column
        )
    }
}

impl std::error::Error for CompileError {}

#[derive(Clone, Copy, Debug)]
enum Builtin {
    Add,
    Less,
    GreaterEqual,
    Not,
    StringEqual,
    IsString,
    StringToNumber,
    NumberToString,
    StringAppend,
    Param,
    Defined,
    RegexQuote,
    Version,
    Allow,
    Deny,
    Debug,
    Path,
    Subpath,
    Prefix,
    Regex,
    VnodeType,
    GlobalName,
    SysctlName,
    SysctlNameRegex,
    ControlName,
    Remote,
    Local,
    SocketDomain,
    SocketProtocol,
    IpcPosixName,
    IokitConnection,
    IokitUserClientClass,
    XpcServiceName,
    Target,
    Literal,
    Extension,
    RequireAll,
    With,
}

#[derive(Clone, Copy, Debug)]
enum OperationValue {
    Default,
    Operations(OperationSet),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    NoLog,
}

#[derive(Clone)]
struct Closure {
    parameters: Vec<String>,
    body: Vec<Expr>,
    environment: Weak<RefCell<Environment>>,
}

#[derive(Clone)]
enum Value {
    Boolean(bool),
    Integer(i64),
    String(String),
    Pattern(String),
    Symbol(String),
    Builtin(Builtin),
    Operation(OperationValue),
    Filter(Filter),
    Modifier(Modifier),
    Closure(Closure),
    Void,
}

impl Value {
    fn type_name(&self) -> &'static str {
        match self {
            Self::Boolean(_) => "boolean",
            Self::Integer(_) => "integer",
            Self::String(_) => "string",
            Self::Pattern(_) => "pattern",
            Self::Symbol(_) => "symbol",
            Self::Builtin(_) | Self::Closure(_) => "procedure",
            Self::Operation(_) => "operation",
            Self::Filter(_) => "filter",
            Self::Modifier(_) => "modifier",
            Self::Void => "void",
        }
    }

    fn truthy(&self) -> bool {
        !matches!(self, Self::Boolean(false))
    }
}

#[derive(Default)]
struct Environment {
    values: HashMap<String, Value>,
    parent: Option<Rc<RefCell<Environment>>>,
}

type EnvironmentRef = Rc<RefCell<Environment>>;

fn lookup(environment: &EnvironmentRef, name: &str) -> Option<Value> {
    let mut current = Some(environment.clone());
    while let Some(at) = current {
        let borrowed = at.borrow();
        if let Some(value) = borrowed.values.get(name) {
            return Some(value.clone());
        }
        current = borrowed.parent.clone();
    }
    None
}

struct Builder {
    version: Option<u8>,
    default: Option<Decision>,
    rules: Vec<Rule>,
    debug_denials: bool,
}

impl Builder {
    fn finish(self) -> Result<CompiledPolicy, CompileError> {
        let version = self
            .version
            .ok_or_else(|| CompileError::global("no version specified"))?;
        let default = self
            .default
            .ok_or_else(|| CompileError::global("no default decision specified"))?;
        Ok(CompiledPolicy(Policy {
            version,
            default,
            rules: self.rules,
            debug_denials: self.debug_denials,
        }))
    }
}

struct Evaluator {
    root: EnvironmentRef,
    parameters: HashMap<String, String>,
    builder: Builder,
    steps: usize,
}

impl Evaluator {
    fn new(parameters: &[(&str, &str)]) -> Self {
        let root = Rc::new(RefCell::new(Environment::default()));
        let mut evaluator = Self {
            root,
            parameters: parameters
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            builder: Builder {
                version: None,
                default: None,
                rules: Vec::new(),
                debug_denials: false,
            },
            steps: 0,
        };
        evaluator.install_builtins();
        evaluator
    }

    fn bind(&self, name: &str, value: Value) {
        self.root.borrow_mut().values.insert(name.to_owned(), value);
    }

    fn install_builtins(&mut self) {
        for (name, builtin) in [
            ("+", Builtin::Add),
            ("<", Builtin::Less),
            (">=", Builtin::GreaterEqual),
            ("not", Builtin::Not),
            ("string=?", Builtin::StringEqual),
            ("string?", Builtin::IsString),
            ("string->number", Builtin::StringToNumber),
            ("number->string", Builtin::NumberToString),
            ("string-append", Builtin::StringAppend),
            ("param", Builtin::Param),
            ("defined?", Builtin::Defined),
            ("regex-quote", Builtin::RegexQuote),
            ("version", Builtin::Version),
            ("allow", Builtin::Allow),
            ("deny", Builtin::Deny),
            ("debug", Builtin::Debug),
            ("path", Builtin::Path),
            ("subpath", Builtin::Subpath),
            ("prefix", Builtin::Prefix),
            ("regex", Builtin::Regex),
            ("vnode-type", Builtin::VnodeType),
            ("global-name", Builtin::GlobalName),
            ("sysctl-name", Builtin::SysctlName),
            ("sysctl-name-regex", Builtin::SysctlNameRegex),
            ("control-name", Builtin::ControlName),
            ("remote", Builtin::Remote),
            ("local", Builtin::Local),
            ("socket-domain", Builtin::SocketDomain),
            ("socket-protocol", Builtin::SocketProtocol),
            ("ipc-posix-name", Builtin::IpcPosixName),
            ("iokit-connection", Builtin::IokitConnection),
            ("iokit-user-client-class", Builtin::IokitUserClientClass),
            ("xpc-service-name", Builtin::XpcServiceName),
            ("target", Builtin::Target),
            ("literal", Builtin::Literal),
            ("extension", Builtin::Extension),
            ("require-all", Builtin::RequireAll),
            ("with", Builtin::With),
        ] {
            self.bind(name, Value::Builtin(builtin));
        }

        for (name, operations) in [
            ("signal", &[147_u16][..]),
            ("file-write*", &[29, 30, 31, 32, 33, 34, 35, 36, 38, 39, 40]),
            ("process-exec", &[120, 121]),
            ("file-read*", &[21, 22, 23, 24]),
            ("mach-lookup", &[95]),
            ("file-read-metadata", &[23]),
            ("file-read-data", &[22]),
            ("file-read-xattr", &[24]),
            ("file-ioctl", &[13]),
            ("file-write-data", &[32]),
            ("file-write-flags", &[34]),
            ("file-write-mode", &[35]),
            ("file-write-owner", &[36]),
            ("file-write-times", &[38]),
            ("file-write-unlink", &[39]),
            ("file-write-xattr", &[40]),
            ("sysctl-read", &[157]),
            ("network-outbound", &[112]),
            (
                "file*",
                &[
                    10, 11, 13, 14, 18, 19, 20, 21, 22, 23, 24, 25, 26, 28, 29, 30, 31, 32, 33, 34,
                    35, 36, 38, 39, 40,
                ],
            ),
            ("network-bind", &[111]),
            ("network-inbound", &[110, 111]),
            ("system-socket", &[183]),
            ("ipc-posix-shm-read-data", &[75]),
            ("ipc-posix-shm", &[74, 75, 76, 77, 78, 79]),
            ("iokit-open", &[63]),
        ] {
            let mut set = OperationSet::default();
            set.extend(operations);
            self.bind(name, Value::Operation(OperationValue::Operations(set)));
        }
        self.bind("default", Value::Operation(OperationValue::Default));

        for (name, value) in [
            ("REGULAR-FILE", Value::Symbol("REGULAR-FILE".to_owned())),
            (
                "CHARACTER-DEVICE",
                Value::Symbol("CHARACTER-DEVICE".to_owned()),
            ),
            ("tcp", Value::Symbol("tcp".to_owned())),
            ("udp", Value::Symbol("udp".to_owned())),
            ("self", Value::Symbol("self".to_owned())),
            ("no-log", Value::Modifier(Modifier::NoLog)),
            ("AF_SYSTEM", Value::Integer(32)),
            ("AF_ROUTE", Value::Integer(17)),
        ] {
            self.bind(name, value);
        }
    }

    fn evaluate(mut self, expressions: &[Expr]) -> Result<CompiledPolicy, CompileError> {
        let root = self.root.clone();
        for expression in expressions {
            self.eval(expression, &root)?;
        }
        self.builder.finish()
    }

    fn step(&mut self, span: Span) -> Result<(), CompileError> {
        self.steps += 1;
        if self.steps > EVALUATION_LIMIT {
            Err(CompileError::at(span, "SBPL evaluation limit exceeded"))
        } else {
            Ok(())
        }
    }

    fn eval(
        &mut self,
        expression: &Expr,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        self.step(expression.span())?;
        match expression {
            Expr::Atom { value, span } => match value {
                Atom::Symbol(name) => lookup(environment, name)
                    .ok_or_else(|| CompileError::at(*span, format!("unbound variable: {name}"))),
                Atom::String(value) => Ok(Value::String(value.clone())),
                Atom::Regex(value) => Ok(Value::Pattern(value.clone())),
                Atom::Integer(value) => Ok(Value::Integer(*value)),
                Atom::Boolean(value) => Ok(Value::Boolean(*value)),
            },
            Expr::Quote { value, span } => match value.as_ref() {
                Expr::Atom {
                    value: Atom::Symbol(value),
                    ..
                } => Ok(Value::Symbol(value.clone())),
                _ => Err(CompileError::at(*span, "only quoted symbols are supported")),
            },
            Expr::List { values, span } => self.eval_list(values, *span, environment),
        }
    }

    fn eval_list(
        &mut self,
        values: &[Expr],
        span: Span,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        let Some(head) = values.first() else {
            return Err(CompileError::at(span, "empty application"));
        };
        if let Some(name) = head.as_symbol() {
            match name {
                "define" => return self.define(&values[1..], span, environment),
                "if" => return self.if_form(&values[1..], span, environment),
                "begin" => return self.sequence(&values[1..], environment),
                "let" => return self.let_form(&values[1..], span, environment),
                "when" => return self.when_form(&values[1..], span, environment),
                _ => {}
            }
        }
        let callable = self.eval(head, environment)?;
        let arguments = values[1..]
            .iter()
            .map(|argument| self.eval(argument, environment))
            .collect::<Result<Vec<_>, _>>()?;
        self.apply(callable, arguments, span)
    }

    fn sequence(
        &mut self,
        expressions: &[Expr],
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        let mut result = Value::Void;
        for expression in expressions {
            result = self.eval(expression, environment)?;
        }
        Ok(result)
    }

    fn define(
        &mut self,
        arguments: &[Expr],
        span: Span,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        if arguments.len() < 2 {
            return Err(CompileError::at(span, "define requires a name and value"));
        }
        if let Some(name) = arguments[0].as_symbol() {
            if arguments.len() != 2 {
                return Err(CompileError::at(
                    span,
                    "variable define has too many values",
                ));
            }
            let value = self.eval(&arguments[1], environment)?;
            environment
                .borrow_mut()
                .values
                .insert(name.to_owned(), value);
            return Ok(Value::Void);
        }
        let Expr::List { values, .. } = &arguments[0] else {
            return Err(CompileError::at(span, "invalid define target"));
        };
        let Some(name) = values.first().and_then(Expr::as_symbol) else {
            return Err(CompileError::at(span, "function define requires a name"));
        };
        let parameters = values[1..]
            .iter()
            .map(|parameter| {
                parameter
                    .as_symbol()
                    .map(str::to_owned)
                    .ok_or_else(|| CompileError::at(parameter.span(), "parameter must be a symbol"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        environment.borrow_mut().values.insert(
            name.to_owned(),
            Value::Closure(Closure {
                parameters,
                body: arguments[1..].to_vec(),
                environment: Rc::downgrade(environment),
            }),
        );
        Ok(Value::Void)
    }

    fn if_form(
        &mut self,
        arguments: &[Expr],
        span: Span,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        if !(2..=3).contains(&arguments.len()) {
            return Err(CompileError::at(span, "if requires two or three arguments"));
        }
        if self.eval(&arguments[0], environment)?.truthy() {
            self.eval(&arguments[1], environment)
        } else if arguments.len() == 3 {
            self.eval(&arguments[2], environment)
        } else {
            Ok(Value::Void)
        }
    }

    fn when_form(
        &mut self,
        arguments: &[Expr],
        span: Span,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        let Some((condition, body)) = arguments.split_first() else {
            return Err(CompileError::at(span, "when requires a condition"));
        };
        if self.eval(condition, environment)?.truthy() {
            self.sequence(body, environment)
        } else {
            Ok(Value::Void)
        }
    }

    fn bindings(
        &mut self,
        expression: &Expr,
        environment: &EnvironmentRef,
    ) -> Result<(Vec<String>, Vec<Value>), CompileError> {
        let Expr::List { values, span } = expression else {
            return Err(CompileError::at(
                expression.span(),
                "let bindings must be a list",
            ));
        };
        let mut names = Vec::with_capacity(values.len());
        let mut initial = Vec::with_capacity(values.len());
        for binding in values {
            let Expr::List {
                values: pair,
                span: pair_span,
            } = binding
            else {
                return Err(CompileError::at(
                    binding.span(),
                    "let binding must be a pair",
                ));
            };
            if pair.len() != 2 {
                return Err(CompileError::at(
                    *pair_span,
                    "let binding must have two values",
                ));
            }
            let name = pair[0]
                .as_symbol()
                .ok_or_else(|| CompileError::at(*span, "let name must be a symbol"))?;
            names.push(name.to_owned());
            initial.push(self.eval(&pair[1], environment)?);
        }
        Ok((names, initial))
    }

    fn let_form(
        &mut self,
        arguments: &[Expr],
        span: Span,
        environment: &EnvironmentRef,
    ) -> Result<Value, CompileError> {
        let Some(first) = arguments.first() else {
            return Err(CompileError::at(span, "let requires bindings"));
        };
        if let Some(name) = first.as_symbol() {
            if arguments.len() < 3 {
                return Err(CompileError::at(
                    span,
                    "named let requires bindings and a body",
                ));
            }
            let (parameters, initial) = self.bindings(&arguments[1], environment)?;
            let named = Rc::new(RefCell::new(Environment {
                values: HashMap::new(),
                parent: Some(environment.clone()),
            }));
            let closure = Closure {
                parameters,
                body: arguments[2..].to_vec(),
                environment: Rc::downgrade(&named),
            };
            named
                .borrow_mut()
                .values
                .insert(name.to_owned(), Value::Closure(closure.clone()));
            return self.call_closure(&closure, initial, span);
        }
        let (names, initial) = self.bindings(first, environment)?;
        let local = Rc::new(RefCell::new(Environment {
            values: names.into_iter().zip(initial).collect(),
            parent: Some(environment.clone()),
        }));
        self.sequence(&arguments[1..], &local)
    }

    fn apply(
        &mut self,
        callable: Value,
        arguments: Vec<Value>,
        span: Span,
    ) -> Result<Value, CompileError> {
        match callable {
            Value::Builtin(builtin) => self.call_builtin(builtin, arguments, span),
            Value::Closure(closure) => self.call_closure(&closure, arguments, span),
            other => Err(CompileError::at(
                span,
                format!("{} is not callable", other.type_name()),
            )),
        }
    }

    fn call_closure(
        &mut self,
        closure: &Closure,
        arguments: Vec<Value>,
        span: Span,
    ) -> Result<Value, CompileError> {
        if closure.parameters.len() != arguments.len() {
            return Err(CompileError::at(span, "wrong number of function arguments"));
        }
        let parent = closure
            .environment
            .upgrade()
            .ok_or_else(|| CompileError::at(span, "function environment expired"))?;
        let local = Rc::new(RefCell::new(Environment {
            values: closure.parameters.iter().cloned().zip(arguments).collect(),
            parent: Some(parent),
        }));
        self.sequence(&closure.body, &local)
    }

    fn arity(&self, arguments: &[Value], expected: usize, span: Span) -> Result<(), CompileError> {
        if arguments.len() == expected {
            Ok(())
        } else {
            Err(CompileError::at(
                span,
                format!("expected {expected} arguments, got {}", arguments.len()),
            ))
        }
    }

    fn integer(&self, value: &Value, span: Span) -> Result<i64, CompileError> {
        let Value::Integer(value) = value else {
            return Err(CompileError::at(
                span,
                format!("expected integer, got {}", value.type_name()),
            ));
        };
        Ok(*value)
    }

    fn string(&self, value: &Value, span: Span) -> Result<String, CompileError> {
        let Value::String(value) = value else {
            return Err(CompileError::at(
                span,
                format!("expected string, got {}", value.type_name()),
            ));
        };
        Ok(value.clone())
    }

    fn pattern(&self, value: &Value, span: Span) -> Result<String, CompileError> {
        match value {
            Value::String(value) | Value::Pattern(value) => Ok(value.clone()),
            _ => Err(CompileError::at(
                span,
                format!("expected pattern, got {}", value.type_name()),
            )),
        }
    }

    fn protocol(&self, value: &Value, span: Span) -> Result<Protocol, CompileError> {
        match value {
            Value::Symbol(value) if value == "tcp" => Ok(Protocol::Tcp),
            Value::Symbol(value) if value == "udp" => Ok(Protocol::Udp),
            _ => Err(CompileError::at(span, "expected tcp or udp")),
        }
    }

    fn named_filter(&self, arguments: &[Value], span: Span) -> Result<Value, CompileError> {
        self.arity(arguments, 1, span)?;
        Ok(Value::Filter(Filter::Name(
            self.string(&arguments[0], span)?,
        )))
    }

    fn regex_filter(&self, arguments: &[Value], span: Span) -> Result<Value, CompileError> {
        self.arity(arguments, 1, span)?;
        let source = self.pattern(&arguments[0], span)?;
        let compiled = crate::matchers::CompiledRegex::new(source.as_bytes()).map_err(|error| {
            CompileError::at(span, format!("invalid regex: Match error {error}"))
        })?;
        Ok(Value::Filter(Filter::Regex(Arc::new(compiled))))
    }

    fn call_builtin(
        &mut self,
        builtin: Builtin,
        arguments: Vec<Value>,
        span: Span,
    ) -> Result<Value, CompileError> {
        match builtin {
            Builtin::Add => {
                let mut sum = 0_i64;
                for value in &arguments {
                    sum = sum
                        .checked_add(self.integer(value, span)?)
                        .ok_or_else(|| CompileError::at(span, "integer overflow"))?;
                }
                Ok(Value::Integer(sum))
            }
            Builtin::Less | Builtin::GreaterEqual => {
                self.arity(&arguments, 2, span)?;
                let left = self.integer(&arguments[0], span)?;
                let right = self.integer(&arguments[1], span)?;
                Ok(Value::Boolean(match builtin {
                    Builtin::Less => left < right,
                    Builtin::GreaterEqual => left >= right,
                    _ => unreachable!(),
                }))
            }
            Builtin::Not => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::Boolean(!arguments[0].truthy()))
            }
            Builtin::StringEqual => {
                self.arity(&arguments, 2, span)?;
                Ok(Value::Boolean(
                    self.string(&arguments[0], span)? == self.string(&arguments[1], span)?,
                ))
            }
            Builtin::IsString => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::Boolean(matches!(arguments[0], Value::String(_))))
            }
            Builtin::StringToNumber => {
                self.arity(&arguments, 1, span)?;
                Ok(self
                    .string(&arguments[0], span)?
                    .parse::<i64>()
                    .map_or(Value::Boolean(false), Value::Integer))
            }
            Builtin::NumberToString => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::String(
                    self.integer(&arguments[0], span)?.to_string(),
                ))
            }
            Builtin::StringAppend => {
                let pattern = arguments
                    .iter()
                    .any(|value| matches!(value, Value::Pattern(_)));
                let mut result = String::new();
                for value in &arguments {
                    result.push_str(&self.pattern(value, span)?);
                }
                Ok(if pattern {
                    Value::Pattern(result)
                } else {
                    Value::String(result)
                })
            }
            Builtin::Param => {
                self.arity(&arguments, 1, span)?;
                let key = self.string(&arguments[0], span)?;
                Ok(self
                    .parameters
                    .get(&key)
                    .cloned()
                    .map_or(Value::Boolean(false), Value::String))
            }
            Builtin::Defined => {
                self.arity(&arguments, 1, span)?;
                let Value::Symbol(name) = &arguments[0] else {
                    return Err(CompileError::at(span, "defined? expects a quoted symbol"));
                };
                Ok(Value::Boolean(lookup(&self.root, name).is_some()))
            }
            Builtin::RegexQuote => {
                self.arity(&arguments, 1, span)?;
                let mut quoted = String::new();
                for character in self.string(&arguments[0], span)?.chars() {
                    if ".^$*+?()[]{}\\|".contains(character) {
                        quoted.push('\\');
                    }
                    quoted.push(character);
                }
                Ok(Value::Pattern(quoted))
            }
            Builtin::Version => {
                self.arity(&arguments, 1, span)?;
                let version = self.integer(&arguments[0], span)?;
                if version != 1 {
                    return Err(CompileError::at(
                        span,
                        format!("unsupported SBPL version {version}"),
                    ));
                }
                if self.builder.version.replace(1).is_some() {
                    return Err(CompileError::at(span, "version specified more than once"));
                }
                Ok(Value::Void)
            }
            Builtin::Allow => self.rule(true, arguments, span),
            Builtin::Deny => self.rule(false, arguments, span),
            Builtin::Debug => {
                self.arity(&arguments, 1, span)?;
                if !matches!(arguments[0], Value::Builtin(Builtin::Deny)) {
                    return Err(CompileError::at(span, "only (debug deny) is supported"));
                }
                self.builder.debug_denials = true;
                Ok(Value::Void)
            }
            Builtin::Path => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::Filter(Filter::Path(
                    self.string(&arguments[0], span)?,
                )))
            }
            Builtin::Subpath => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::Filter(Filter::Subpath(
                    self.string(&arguments[0], span)?,
                )))
            }
            Builtin::Prefix => {
                self.arity(&arguments, 1, span)?;
                Ok(Value::Filter(Filter::Prefix(
                    self.string(&arguments[0], span)?,
                )))
            }
            Builtin::Regex | Builtin::SysctlNameRegex => self.regex_filter(&arguments, span),
            Builtin::VnodeType => {
                self.arity(&arguments, 1, span)?;
                let kind = match &arguments[0] {
                    Value::Symbol(name) if name == "REGULAR-FILE" => VnodeType::RegularFile,
                    Value::Symbol(name) if name == "CHARACTER-DEVICE" => VnodeType::CharacterDevice,
                    _ => return Err(CompileError::at(span, "unsupported vnode type")),
                };
                Ok(Value::Filter(Filter::Vnode(kind)))
            }
            Builtin::GlobalName
            | Builtin::SysctlName
            | Builtin::ControlName
            | Builtin::IpcPosixName
            | Builtin::IokitConnection
            | Builtin::IokitUserClientClass
            | Builtin::XpcServiceName
            | Builtin::Literal => self.named_filter(&arguments, span),
            Builtin::Remote | Builtin::Local => {
                self.arity(&arguments, 1, span)?;
                let protocol = self.protocol(&arguments[0], span)?;
                Ok(Value::Filter(Filter::Endpoint(match builtin {
                    Builtin::Remote => Endpoint::Remote(protocol),
                    Builtin::Local => Endpoint::Local(protocol),
                    _ => unreachable!(),
                })))
            }
            Builtin::SocketDomain | Builtin::SocketProtocol => {
                self.arity(&arguments, 1, span)?;
                let value = i32::try_from(self.integer(&arguments[0], span)?)
                    .map_err(|_| CompileError::at(span, "socket value is out of range"))?;
                Ok(Value::Filter(match builtin {
                    Builtin::SocketDomain => Filter::SocketDomain(value),
                    Builtin::SocketProtocol => Filter::SocketProtocol(value),
                    _ => unreachable!(),
                }))
            }
            Builtin::Target => {
                self.arity(&arguments, 1, span)?;
                if !matches!(&arguments[0], Value::Symbol(name) if name == "self") {
                    return Err(CompileError::at(span, "only target self is supported"));
                }
                Ok(Value::Filter(Filter::TargetSelf))
            }
            Builtin::Extension => {
                self.arity(&arguments, 1, span)?;
                self.string(&arguments[0], span)?;
                Ok(Value::Filter(Filter::Extension))
            }
            Builtin::RequireAll => {
                let filters = arguments
                    .into_iter()
                    .map(|value| match value {
                        Value::Filter(filter) => Ok(filter),
                        other => Err(CompileError::at(
                            span,
                            format!("require-all expected filter, got {}", other.type_name()),
                        )),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Value::Filter(Filter::All(filters)))
            }
            Builtin::With => {
                self.arity(&arguments, 1, span)?;
                let Value::Modifier(modifier) = arguments[0] else {
                    return Err(CompileError::at(span, "with expected a modifier"));
                };
                Ok(Value::Modifier(modifier))
            }
        }
    }

    fn rule(
        &mut self,
        allow: bool,
        arguments: Vec<Value>,
        span: Span,
    ) -> Result<Value, CompileError> {
        let mut operations = OperationSet::default();
        let mut default = false;
        let mut filters = Vec::new();
        let mut no_log = false;
        for value in arguments {
            match value {
                Value::Operation(OperationValue::Default) => default = true,
                Value::Operation(OperationValue::Operations(set)) => operations.union(set),
                Value::Filter(filter) => filters.push(filter),
                Value::Modifier(Modifier::NoLog) => no_log = true,
                other => {
                    return Err(CompileError::at(
                        span,
                        format!(
                            "rule expected operation or filter, got {}",
                            other.type_name()
                        ),
                    ));
                }
            }
        }
        if default {
            if operations != OperationSet::default() || !filters.is_empty() {
                return Err(CompileError::at(
                    span,
                    "default cannot be combined with operations or filters",
                ));
            }
            self.builder.default = Some(if allow {
                Decision::Allow
            } else {
                Decision::Deny { no_log }
            });
            return Ok(Value::Void);
        }
        if operations == OperationSet::default() {
            return Err(CompileError::at(span, "rule has no operation"));
        }
        if !allow {
            return Err(CompileError::at(
                span,
                "specific deny rules are not yet in the verified policy surface",
            ));
        }
        if no_log {
            return Err(CompileError::at(
                span,
                "no-log is only supported on deny default",
            ));
        }
        if filters.is_empty() {
            filters.push(Filter::Any);
        }
        self.builder.rules.extend(
            filters
                .into_iter()
                .map(|filter| Rule { operations, filter }),
        );
        Ok(Value::Void)
    }
}

pub(super) fn compile(
    source: &str,
    parameters: &[(&str, &str)],
) -> Result<CompiledPolicy, CompileError> {
    let expressions = sbpl::parse(source).map_err(|error| CompileError {
        message: error.message,
        line: error.span.line,
        column: error.span.column,
    })?;
    Evaluator::new(parameters).evaluate(&expressions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const PROFILE: &str = r#"
        (version 1)
        (define (param-true? str) (string=? (param str) "TRUE"))
        (define (param-defined? str) (string? (param str)))
        (define bundle-id "BUNDLE_ID")
        (define cache-dir "CACHE_DIR")
        (define filter-syscalls "FILTER_SYSCALLS")
        (if (not (defined? 'path)) (define path literal))
        (if (not (defined? 'iokit-registry-entry-class))
            (define iokit-registry-entry-class iokit-user-client-class))
        (deny default (with no-log))
        (if (param-true? "ENABLE_LOGGING") (debug deny))
        (allow signal (target self))
        (allow file-read-data
            (path "/etc/hosts")
            (regex (string-append #"^/Library/Preferences/"
                                  (regex-quote (param bundle-id)) #"\\.plist$")))
        (allow file-read* file-write* (subpath (param cache-dir)))
        (allow file-write-data
            (require-all (path "/tmp/log") (vnode-type REGULAR-FILE)))
        (allow mach-lookup (global-name "com.apple.system.logger"))
        (allow sysctl-read
            (sysctl-name "kern.osversion")
            (sysctl-name-regex #"^net\\.routetable"))
        (allow network-outbound (remote tcp) (remote udp))
        (allow network-bind network-inbound (local tcp) (local udp))
        (allow system-socket
            (require-all (socket-domain AF_SYSTEM) (socket-protocol 2))
            (socket-domain AF_ROUTE))
        (allow ipc-posix-shm-read-data
            (ipc-posix-name "apple.shm.notification_center"))
        (let ((count (string->number (param "PATH_COUNT"))))
          (let loop ((i 0))
            (if (< i count)
              (begin
                (allow file* (subpath
                  (param (string-append "PATH_" (number->string i)))))
                (loop (+ i 1))))))
        (if (param-true? filter-syscalls)
          (when (defined? 'syscall-unix)
            (allow syscall-unix (syscall-number SYS_open))))
    "#;

    fn compiled() -> CompiledPolicy {
        compile(
            PROFILE,
            &[
                ("BUNDLE_ID", "com.basemark.basemarkgpu"),
                ("CACHE_DIR", "/var/cache/basemark"),
                ("FILTER_SYSCALLS", "FALSE"),
                ("ENABLE_LOGGING", "FALSE"),
                ("PATH_COUNT", "1"),
                ("PATH_0", "/var/storage"),
            ],
        )
        .unwrap()
    }

    #[test]
    fn evaluates_functions_conditionals_named_let_and_parameters() {
        let policy = compiled();
        assert_eq!(policy.version(), 1);
        assert!(!policy.debug_denials());
        assert_eq!(policy.0.default, Decision::Deny { no_log: true });

        assert_eq!(
            policy.decide(PolicyQuery::new(operation::FILE_READ_DATA).text("/etc/hosts")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::FILE_READ_DATA)
                    .text("/Library/Preferences/com.basemark.basemarkgpu.plist")
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::FILE_READ_DATA).text("/home/secret")),
            Decision::Deny { no_log: true }
        );
        assert_eq!(
            policy
                .decide(PolicyQuery::new(operation::FILE_WRITE_CREATE).text("/var/storage/child")),
            Decision::Allow
        );
    }

    #[test]
    fn applies_subpath_boundaries_and_exact_operation_expansions() {
        let policy = compiled();
        assert_eq!(
            policy
                .decide(PolicyQuery::new(operation::FILE_WRITE_DATA).text("/var/cache/basemark/a")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::FILE_WRITE_DATA).text("/var/cache/basemark-old/a")
            ),
            Decision::Deny { no_log: true }
        );
        // Apple's file-write* expansion deliberately excludes operation37,
        // file-write-setugid.
        assert_eq!(
            policy.decide(PolicyQuery::new(37).text("/var/cache/basemark/a")),
            Decision::Deny { no_log: true }
        );
    }

    #[test]
    fn evaluates_typed_name_endpoint_socket_vnode_and_target_filters() {
        let policy = compiled();
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::MACH_LOOKUP).text("com.apple.system.logger")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SYSCTL_READ).text("net.routetable.0")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::NETWORK_OUTBOUND)
                    .endpoint(Endpoint::Remote(Protocol::Tcp))
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::NETWORK_INBOUND)
                    .endpoint(Endpoint::Local(Protocol::Udp))
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SYSTEM_SOCKET).socket(32, 2)),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SYSTEM_SOCKET).socket(32, 3)),
            Decision::Deny { no_log: true }
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::FILE_WRITE_DATA)
                    .text("/tmp/log")
                    .vnode(VnodeType::RegularFile)
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::FILE_WRITE_DATA)
                    .text("/tmp/log")
                    .vnode(VnodeType::CharacterDevice)
            ),
            Decision::Deny { no_log: true }
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SIGNAL).target_self()),
            Decision::Allow
        );
    }

    #[test]
    fn fails_closed_on_missing_parameters_active_unknowns_and_specific_denies() {
        let error = compile(
            "(version 1) (deny default) (allow file-read* (path (param \"MISSING\")))",
            &[],
        )
        .unwrap_err();
        assert!(error.message().contains("expected string, got boolean"));

        let error =
            compile("(version 1) (deny default) (allow unknown-operation)", &[]).unwrap_err();
        assert!(
            error
                .message()
                .contains("unbound variable: unknown-operation")
        );

        let error = compile(
            "(version 1) (deny default) (deny file-read* (path \"/secret\"))",
            &[],
        )
        .unwrap_err();
        assert!(
            error
                .message()
                .contains("specific deny rules are not yet in the verified policy surface")
        );
    }

    #[test]
    fn rejects_unverified_versions_instead_of_reusing_version_one_definitions() {
        let error = compile("(version 2) (deny default)", &[]).unwrap_err();
        assert_eq!(error.message(), "unsupported SBPL version 2");
        assert_eq!((error.line(), error.column()), (1, 1));
    }

    #[test]
    fn compiles_the_exact_captured_basemark_profile_when_supplied() {
        let Ok(path) = std::env::var("ROSEMARY_BASEMARK_SBPL_PROFILE") else {
            return;
        };
        let source = std::fs::read_to_string(path).unwrap();
        assert_eq!(source.len(), 12_390);
        let digest = Sha256::digest(source.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            digest,
            "f85e1c9f34575320075eba21807176744e7515b4acc7b066884e379774dcb946"
        );
        let policy = compile(
            &source,
            &[
                ("DISABLE_SANDBOX_DENIAL_LOGGING", "TRUE"),
                ("BUNDLE_ID", "com.basemark.basemarkgpu"),
                ("LOG_FILE_PATH", ""),
                ("NETWORK_SERVICE_STORAGE_PATHS_COUNT", "1"),
                ("DARWIN_USER_CACHE_DIR", "/Volumes/Host/proc/self/fd/290"),
                ("FILTER_SYSCALLS_DEBUG", "FALSE"),
                ("DARWIN_USER_DIR", "/Volumes/Host/proc/self/fd/290"),
                ("USER_HOMEDIR_AS_LITERAL", "/Volumes/Host/proc/self/fd/475"),
                ("FILTER_SYSCALLS", "FALSE"),
                ("BROWSER_PID", "27"),
                ("ENABLE_LOGGING", "FALSE"),
                (
                    "NETWORK_SERVICE_STORAGE_PATH_0",
                    "/Volumes/Host/proc/self/fd/290",
                ),
                ("OS_VERSION", "1500"),
                ("BUNDLE_PATH", "/Volumes/Host/proc/self/fd/475"),
                ("DARWIN_USER_TEMP_DIR", "/Volumes/Host/proc/self/fd/290"),
                ("CURRENT_PID", "64"),
                (
                    "EXECUTABLE_PATH",
                    "/Volumes/Host/app/BasemarkGPU.app/Contents/Frameworks/\
                     BasemarkGPU Helper.app/Contents/MacOS/BasemarkGPU Helper",
                ),
            ],
        )
        .unwrap();

        assert_eq!(policy.version(), 1);
        assert!(!policy.debug_denials());
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::FILE_READ_DATA).text("/etc/hosts")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::FILE_WRITE_CREATE)
                    .text("/Volumes/Host/proc/self/fd/290/cache")
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::MACH_LOOKUP)
                    .text("com.basemark.basemarkgpu.MachPortRendezvousServer.27")
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SYSCTL_READ).text("kern.osrelease")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::NETWORK_OUTBOUND)
                    .endpoint(Endpoint::Remote(Protocol::Tcp))
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SIGNAL).target_self()),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::FILE_READ_DATA).text("/home/secret")),
            Decision::Deny { no_log: true }
        );
    }

    #[test]
    fn compiles_the_exact_captured_basemark_renderer_profile_when_supplied() {
        let Ok(path) = std::env::var("ROSEMARY_BASEMARK_RENDERER_SBPL_PROFILE") else {
            return;
        };
        let source = std::fs::read_to_string(path).unwrap();
        assert_eq!(source.len(), 2_190);
        let digest = Sha256::digest(source.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            digest,
            "ed509f2aa945c3da6644c6dd11a4af500babcb1187085e326af7185295cbd157"
        );
        let policy = compile(
            &source,
            &[
                (
                    "BUNDLE_VERSION_PATH",
                    "/Volumes/Host/app/BasemarkGPU.app/Contents/Frameworks/\
                     Electron Framework.framework",
                ),
                ("DISABLE_SANDBOX_DENIAL_LOGGING", "TRUE"),
                ("ELCAP_OR_LATER", "TRUE"),
                ("ENABLE_LOGGING", "FALSE"),
                (
                    "FIELD_TRIAL_SERVER_NAME",
                    "com.basemark.basemarkgpu.MachPortRendezvousServer.27",
                ),
                ("MACOS_1013", "FALSE"),
                ("USER_HOMEDIR_AS_LITERAL", "/Users/euriph"),
            ],
        )
        .unwrap();
        assert_eq!(policy.version(), 1);
        assert_eq!(
            policy.decide(
                PolicyQuery::new(operation::MACH_LOOKUP)
                    .text("com.basemark.basemarkgpu.MachPortRendezvousServer.27")
            ),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::SYSCTL_READ).text("any.key")),
            Decision::Allow
        );
        assert_eq!(
            policy.decide(PolicyQuery::new(operation::FILE_READ_DATA).text(
                "/Volumes/Host/app/BasemarkGPU.app/Contents/Frameworks/\
                     Electron Framework.framework/Resources/resources.pak"
            )),
            Decision::Allow
        );
    }
}

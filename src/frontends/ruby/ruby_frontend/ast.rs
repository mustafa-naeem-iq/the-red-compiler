#[derive(Clone, Debug)]
pub(super) struct Program {
    pub(super) modules: Vec<ModuleDef>,
    pub(super) classes: Vec<ClassDef>,
    pub(super) functions: Vec<FnDef>,
    pub(super) constants: Vec<(String, Expr)>,
    pub(super) top_level: Vec<Stmt>,
}

#[derive(Clone, Debug)]
pub(super) struct ModuleDef {
    pub(super) name: String,
    pub(super) constants: Vec<(String, Expr)>,
    pub(super) methods: Vec<FnDef>,
}

#[derive(Clone, Debug)]
pub(super) struct ClassDef {
    pub(super) name: String,
    pub(super) parent: Option<String>,
    pub(super) includes: Vec<String>,
    pub(super) constants: Vec<(String, Expr)>,
    pub(super) methods: Vec<FnDef>,
}

#[derive(Clone, Debug)]
pub(super) struct ParamSpec {
    pub(super) name: String,
    pub(super) default: Option<Expr>,
}

#[derive(Clone, Debug)]
pub(super) struct KwParamSpec {
    pub(super) name: String,
    pub(super) default: Option<Expr>,
}

pub(super) fn is_class_method_name(name: &str) -> bool {
    name.starts_with("self.") || (name.starts_with("__super_") && name.contains("_self."))
}

#[derive(Clone, Debug)]
pub(super) struct FnDef {
    pub(super) name: String,
    pub(super) params: Vec<ParamSpec>,
    pub(super) rest_param: Option<String>,
    pub(super) kw_params: Vec<KwParamSpec>,
    pub(super) kw_rest_param: Option<String>,
    pub(super) block_param: Option<String>,
    pub(super) body: Vec<Stmt>,
    pub(super) super_target: Option<String>,
    pub(super) def_line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Match,
    NotMatch,
}

#[derive(Clone, Debug)]
pub(super) enum AssignTarget {
    Local(String),
    Ivar(String),
    Discard,
    SplatLocal(String),
    SplatIvar(String),
    SplatDiscard,
}

#[derive(Clone, Debug)]
pub(super) enum Stmt {
    Assign {
        name: String,
        value: Expr,
    },
    MultiAssign {
        targets: Vec<AssignTarget>,
        values: Vec<Expr>,
    },
    CompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
    },
    IvarAssign {
        name: String,
        value: Expr,
    },
    IvarCompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
    },
    OrAssign {
        name: String,
        value: Expr,
    },
    AndAssign {
        name: String,
        value: Expr,
    },
    IvarOrAssign {
        name: String,
        value: Expr,
    },
    IvarAndAssign {
        name: String,
        value: Expr,
    },
    IndexAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    IndexOrAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    IndexAndAssign {
        target: Expr,
        key: Expr,
        value: Expr,
    },
    AttrOrAssign {
        receiver: Expr,
        method: String,
        value: Expr,
    },
    AttrAndAssign {
        receiver: Expr,
        method: String,
        value: Expr,
    },
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    Break,
    Next,
    Raise(Expr),
    Return(Option<Expr>),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub(super) struct Block {
    pub(super) params: Vec<ParamSpec>,
    pub(super) rest_param: Option<String>,
    pub(super) body: Vec<Stmt>,
    pub(super) closure_id: Option<usize>,
}

#[derive(Clone, Debug)]
pub(super) enum Expr {
    Int(i64),
    Float(f64),
    Bool(bool),
    Nil,
    Sym(String),
    Const(String),
    Str(String),
    Regex {
        pattern: String,
        flags: String,
    },
    Splat(Box<Expr>),
    DoubleSplat(Box<Expr>),
    Var(String),
    Ivar(String),
    SelfRef,
    Array(Vec<Expr>),
    Hash(Vec<(Expr, Expr)>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        exclusive: bool,
    },
    Index(Box<Expr>, Box<Expr>),
    IndexCompoundAssign {
        target: Box<Expr>,
        key: Box<Expr>,
        op: BinOp,
        value: Box<Expr>,
    },
    Defined(Box<Expr>),
    Call {
        name: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    SafeCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    Super {
        explicit_args: Option<Vec<Expr>>,
        kw_args: Vec<(String, Expr)>,
        block: Option<Block>,
        block_arg: Option<Box<Expr>>,
    },
    Lambda {
        params: Vec<ParamSpec>,
        rest_param: Option<String>,
        kw_rest_param: Option<String>,
        body: Vec<Stmt>,
        closure_id: usize,
    },
    Yield(Vec<Expr>),
    BlockGiven,
    NewObject {
        class_name: String,
        args: Vec<Expr>,
        kw_args: Vec<(String, Expr)>,
    },
    If {
        cond: Box<Expr>,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    Case {
        subject: Box<Expr>,
        whens: Vec<(Vec<Expr>, Vec<Stmt>)>,
        else_body: Vec<Stmt>,
    },
    Begin {
        body: Vec<Stmt>,
        rescue_var: Option<String>,
        rescue_body: Vec<Stmt>,
        ensure_body: Vec<Stmt>,
    },
}

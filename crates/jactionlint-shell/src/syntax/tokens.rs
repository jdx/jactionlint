// Ported from syntax/tokens.go and syntax/token_string.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The tokens of the lexer and the operators of the nodes, which are tokens in mvdan.cc/sh.
//!
//! Only the tokens and operators which the bash variant can produce are here: the zsh ones (`&|`, `&!`, `>>|`,
//! `&>|`, `&>>|`, `&&=` and the like, `:#`, `:|`, `:*`) are left out.

use std::fmt;

/// A token of the lexer. The ones after [`Token::RealTokenBoundary`] print as their source text.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Token {
    Illegal,
    Eof,
    Newl,
    Lit,
    LitWord,
    LitRedir,
    RealTokenBoundary,
    SglQuote,
    DblQuote,
    BckQuote,
    And,
    AndAnd,
    OrOr,
    Or,
    OrAnd,
    Dollar,
    DollSglQuote,
    DollDblQuote,
    DollBrace,
    DollBrack,
    DollParen,
    DollDblParen,
    LeftBrace,
    LeftBrack,
    DblLeftBrack,
    LeftParen,
    DblLeftParen,
    RightBrace,
    RightBrack,
    DblRightBrack,
    RightParen,
    DblRightParen,
    Semicolon,
    DblSemicolon,
    SemiAnd,
    DblSemiAnd,
    SemiOr,
    ExclMark,
    Tilde,
    AddAdd,
    SubSub,
    Star,
    Power,
    Equal,
    Nequal,
    Lequal,
    Gequal,
    AddAssgn,
    SubAssgn,
    MulAssgn,
    QuoAssgn,
    RemAssgn,
    AndAssgn,
    OrAssgn,
    XorAssgn,
    ShlAssgn,
    ShrAssgn,
    RdrOut,
    AppOut,
    RdrIn,
    RdrInOut,
    DplIn,
    DplOut,
    RdrClob,
    AppClob,
    Hdoc,
    DashHdoc,
    WordHdoc,
    RdrAll,
    RdrAllClob,
    AppAll,
    AppAllClob,
    CmdIn,
    AssgnParen,
    CmdOut,
    Plus,
    ColPlus,
    Minus,
    ColMinus,
    Quest,
    ColQuest,
    Assgn,
    ColAssgn,
    Perc,
    DblPerc,
    Hash,
    DblHash,
    ColHash,
    ColPipe,
    ColStar,
    Caret,
    DblCaret,
    Comma,
    DblComma,
    At,
    Slash,
    DblSlash,
    Period,
    Colon,
    TsExists,
    TsRegFile,
    TsDirect,
    TsCharSp,
    TsBlckSp,
    TsNmPipe,
    TsSocket,
    TsSmbLink,
    TsSticky,
    TsGidSet,
    TsUidSet,
    TsGrpOwn,
    TsUsrOwn,
    TsModif,
    TsRead,
    TsWrite,
    TsExec,
    TsNoEmpty,
    TsFdTerm,
    TsEmpStr,
    TsNempStr,
    TsOptSet,
    TsVarSet,
    TsRefVar,
    TsReMatch,
    TsNewer,
    TsOlder,
    TsDevIno,
    TsEql,
    TsNeq,
    TsLeq,
    TsGeq,
    TsLss,
    TsGtr,
    GlobQuest,
    GlobStar,
    GlobPlus,
    GlobAt,
    GlobExcl,
}

impl Token {
    /// The text of the token, as `String` of the Go token (the names of the tokens without source text are those of
    /// mvdan.cc/sh, such as `EOF` and `LitWord`).
    pub fn as_str(self) -> &'static str {
        use Token::*;
        match self {
            Illegal => "illegalTok",
            Eof => "EOF",
            Newl => "Newl",
            Lit => "Lit",
            LitWord => "LitWord",
            LitRedir => "LitRedir",
            RealTokenBoundary => "realTokenBoundary",
            SglQuote => "'",
            DblQuote => "\"",
            BckQuote => "`",
            And => "&",
            AndAnd => "&&",
            OrOr => "||",
            Or => "|",
            OrAnd => "|&",
            Dollar => "$",
            DollSglQuote => "$'",
            DollDblQuote => "$\"",
            DollBrace => "${",
            DollBrack => "$[",
            DollParen => "$(",
            DollDblParen => "$((",
            LeftBrace => "{",
            LeftBrack => "[",
            DblLeftBrack => "[[",
            LeftParen => "(",
            DblLeftParen => "((",
            RightBrace => "}",
            RightBrack => "]",
            DblRightBrack => "]]",
            RightParen => ")",
            DblRightParen => "))",
            Semicolon => ";",
            DblSemicolon => ";;",
            SemiAnd => ";&",
            DblSemiAnd => ";;&",
            SemiOr => ";|",
            ExclMark => "!",
            Tilde => "~",
            AddAdd => "++",
            SubSub => "--",
            Star => "*",
            Power => "**",
            Equal => "==",
            Nequal => "!=",
            Lequal => "<=",
            Gequal => ">=",
            AddAssgn => "+=",
            SubAssgn => "-=",
            MulAssgn => "*=",
            QuoAssgn => "/=",
            RemAssgn => "%=",
            AndAssgn => "&=",
            OrAssgn => "|=",
            XorAssgn => "^=",
            ShlAssgn => "<<=",
            ShrAssgn => ">>=",
            RdrOut => ">",
            AppOut => ">>",
            RdrIn => "<",
            RdrInOut => "<>",
            DplIn => "<&",
            DplOut => ">&",
            RdrClob => ">|",
            AppClob => ">>|",
            Hdoc => "<<",
            DashHdoc => "<<-",
            WordHdoc => "<<<",
            RdrAll => "&>",
            RdrAllClob => "&>|",
            AppAll => "&>>",
            AppAllClob => "&>>|",
            CmdIn => "<(",
            AssgnParen => "=(",
            CmdOut => ">(",
            Plus => "+",
            ColPlus => ":+",
            Minus => "-",
            ColMinus => ":-",
            Quest => "?",
            ColQuest => ":?",
            Assgn => "=",
            ColAssgn => ":=",
            Perc => "%",
            DblPerc => "%%",
            Hash => "#",
            DblHash => "##",
            ColHash => ":#",
            ColPipe => ":|",
            ColStar => ":*",
            Caret => "^",
            DblCaret => "^^",
            Comma => ",",
            DblComma => ",,",
            At => "@",
            Slash => "/",
            DblSlash => "//",
            Period => ".",
            Colon => ":",
            TsExists => "-e",
            TsRegFile => "-f",
            TsDirect => "-d",
            TsCharSp => "-c",
            TsBlckSp => "-b",
            TsNmPipe => "-p",
            TsSocket => "-S",
            TsSmbLink => "-L",
            TsSticky => "-k",
            TsGidSet => "-g",
            TsUidSet => "-u",
            TsGrpOwn => "-G",
            TsUsrOwn => "-O",
            TsModif => "-N",
            TsRead => "-r",
            TsWrite => "-w",
            TsExec => "-x",
            TsNoEmpty => "-s",
            TsFdTerm => "-t",
            TsEmpStr => "-z",
            TsNempStr => "-n",
            TsOptSet => "-o",
            TsVarSet => "-v",
            TsRefVar => "-R",
            TsReMatch => "=~",
            TsNewer => "-nt",
            TsOlder => "-ot",
            TsDevIno => "-ef",
            TsEql => "-eq",
            TsNeq => "-ne",
            TsLeq => "-le",
            TsGeq => "-ge",
            TsLss => "-lt",
            TsGtr => "-gt",
            GlobQuest => "?(",
            GlobStar => "*(",
            GlobPlus => "+(",
            GlobAt => "@(",
            GlobExcl => "!(",
        }
    }

    pub(crate) fn is_lit(self) -> bool {
        matches!(self, Token::Lit | Token::LitWord | Token::LitRedir)
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Defines an operator: an enum whose variants are tokens, as the operator types of mvdan.cc/sh are.
macro_rules! operator {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $tok:ident,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)*
        }

        impl $name {
            /// The token of the operator.
            pub fn token(self) -> Token {
                match self {
                    $($name::$variant => Token::$tok,)*
                }
            }

            /// The operator which is the token, if any.
            pub fn from_token(tok: Token) -> Option<Self> {
                match tok {
                    $(Token::$tok => Some($name::$variant),)*
                    _ => None,
                }
            }

            /// The text of the operator, such as `>>`.
            pub fn as_str(self) -> &'static str {
                self.token().as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

operator!(
    /// The operator of a [`Redirect`](super::Redirect).
    RedirOperator {
        RdrOut = RdrOut,
        AppOut = AppOut,
        RdrIn = RdrIn,
        RdrInOut = RdrInOut,
        DplIn = DplIn,
        DplOut = DplOut,
        RdrClob = RdrClob,
        /// `>>|`, zsh only: always a parse error in bash.
        AppClob = AppClob,
        Hdoc = Hdoc,
        DashHdoc = DashHdoc,
        WordHdoc = WordHdoc,
        RdrAll = RdrAll,
        /// `&>|`, zsh only: always a parse error in bash.
        RdrAllClob = RdrAllClob,
        AppAll = AppAll,
        /// `&>>|`, zsh only: always a parse error in bash.
        AppAllClob = AppAllClob,
    }
);

operator!(
    /// The operator of a [`ProcSubst`](super::ProcSubst).
    ProcOperator {
        CmdIn = CmdIn,
        /// `=(`, zsh only: always a parse error in bash.
        CmdInTemp = AssgnParen,
        CmdOut = CmdOut,
    }
);

operator!(
    /// The operator of an [`ExtGlob`](super::ExtGlob).
    GlobOperator {
        GlobZeroOrOne = GlobQuest,
        GlobZeroOrMore = GlobStar,
        GlobOneOrMore = GlobPlus,
        GlobOne = GlobAt,
        GlobExcept = GlobExcl,
    }
);

operator!(
    /// The operator of a [`BinaryCmd`](super::BinaryCmd).
    BinCmdOperator {
        AndStmt = AndAnd,
        OrStmt = OrOr,
        Pipe = Or,
        PipeAll = OrAnd,
    }
);

operator!(
    /// The operator which ends a [`CaseItem`](super::CaseItem).
    CaseOperator {
        Break = DblSemicolon,
        Fallthrough = SemiAnd,
        Resume = DblSemiAnd,
        ResumeKorn = SemiOr,
    }
);

operator!(
    /// The operator of `${!prefix*}` and `${!prefix@}`.
    ParNamesOperator {
        NamesPrefix = Star,
        NamesPrefixWords = At,
    }
);

operator!(
    /// The operator of an [`Expansion`](super::Expansion).
    ParExpOperator {
        AlternateUnset = Plus,
        AlternateUnsetOrNull = ColPlus,
        DefaultUnset = Minus,
        DefaultUnsetOrNull = ColMinus,
        ErrorUnset = Quest,
        ErrorUnsetOrNull = ColQuest,
        AssignUnset = Assgn,
        AssignUnsetOrNull = ColAssgn,
        RemSmallSuffix = Perc,
        RemLargeSuffix = DblPerc,
        RemSmallPrefix = Hash,
        RemLargePrefix = DblHash,
        /// `:#`, zsh only: always a parse error in bash.
        MatchEmpty = ColHash,
        /// `:|`, zsh only: always a parse error in bash.
        ArrayExclude = ColPipe,
        /// `:*`, zsh only: always a parse error in bash.
        ArrayIntersect = ColStar,
        UpperFirst = Caret,
        UpperAll = DblCaret,
        LowerFirst = Comma,
        LowerAll = DblComma,
        OtherParamOps = At,
        /// `*` in `${!prefix*word}`, which mvdan.cc/sh accepts as an operator but does not name.
        ExclStar = Star,
    }
);

operator!(
    /// The operator of an [`UnaryArithm`](super::UnaryArithm).
    UnAritOperator {
        Not = ExclMark,
        BitNegation = Tilde,
        Inc = AddAdd,
        Dec = SubSub,
        Plus = Plus,
        Minus = Minus,
    }
);

operator!(
    /// The operator of a [`BinaryArithm`](super::BinaryArithm).
    BinAritOperator {
        Add = Plus,
        Sub = Minus,
        Mul = Star,
        Quo = Slash,
        Rem = Perc,
        Pow = Power,
        Eql = Equal,
        Gtr = RdrOut,
        Lss = RdrIn,
        Neq = Nequal,
        Leq = Lequal,
        Geq = Gequal,
        And = And,
        Or = Or,
        Xor = Caret,
        Shr = AppOut,
        Shl = Hdoc,
        AndArit = AndAnd,
        OrArit = OrOr,
        XorBool = DblCaret,
        Comma = Comma,
        TernQuest = Quest,
        TernColon = Colon,
        Assgn = Assgn,
        AddAssgn = AddAssgn,
        SubAssgn = SubAssgn,
        MulAssgn = MulAssgn,
        QuoAssgn = QuoAssgn,
        RemAssgn = RemAssgn,
        AndAssgn = AndAssgn,
        OrAssgn = OrAssgn,
        XorAssgn = XorAssgn,
        ShlAssgn = ShlAssgn,
        ShrAssgn = ShrAssgn,
    }
);

operator!(
    /// The operator of an [`UnaryTest`](super::UnaryTest).
    UnTestOperator {
        TsExists = TsExists,
        TsRegFile = TsRegFile,
        TsDirect = TsDirect,
        TsCharSp = TsCharSp,
        TsBlckSp = TsBlckSp,
        TsNmPipe = TsNmPipe,
        TsSocket = TsSocket,
        TsSmbLink = TsSmbLink,
        TsSticky = TsSticky,
        TsGidSet = TsGidSet,
        TsUidSet = TsUidSet,
        TsGrpOwn = TsGrpOwn,
        TsUsrOwn = TsUsrOwn,
        TsModif = TsModif,
        TsRead = TsRead,
        TsWrite = TsWrite,
        TsExec = TsExec,
        TsNoEmpty = TsNoEmpty,
        TsFdTerm = TsFdTerm,
        TsEmpStr = TsEmpStr,
        TsNempStr = TsNempStr,
        TsOptSet = TsOptSet,
        TsVarSet = TsVarSet,
        TsRefVar = TsRefVar,
        TsNot = ExclMark,
        TsParen = LeftParen,
    }
);

operator!(
    /// The operator of a [`BinaryTest`](super::BinaryTest).
    BinTestOperator {
        TsReMatch = TsReMatch,
        TsNewer = TsNewer,
        TsOlder = TsOlder,
        TsDevIno = TsDevIno,
        TsEql = TsEql,
        TsNeq = TsNeq,
        TsLeq = TsLeq,
        TsGeq = TsGeq,
        TsLss = TsLss,
        TsGtr = TsGtr,
        AndTest = AndAnd,
        OrTest = OrOr,
        TsMatchShort = Assgn,
        TsMatch = Equal,
        TsNoMatch = Nequal,
        TsBefore = RdrIn,
        TsAfter = RdrOut,
    }
);

/// testUnaryOp of lexer.go: the operator of a word of a test, as a token, or [`Token::Illegal`].
pub(crate) fn test_unary_op(val: &str) -> Token {
    use Token::*;
    match val {
        "!" => ExclMark,
        "-e" | "-a" => TsExists,
        "-f" => TsRegFile,
        "-d" => TsDirect,
        "-c" => TsCharSp,
        "-b" => TsBlckSp,
        "-p" => TsNmPipe,
        "-S" => TsSocket,
        "-L" | "-h" => TsSmbLink,
        "-k" => TsSticky,
        "-g" => TsGidSet,
        "-u" => TsUidSet,
        "-G" => TsGrpOwn,
        "-O" => TsUsrOwn,
        "-N" => TsModif,
        "-r" => TsRead,
        "-w" => TsWrite,
        "-x" => TsExec,
        "-s" => TsNoEmpty,
        "-t" => TsFdTerm,
        "-z" => TsEmpStr,
        "-n" => TsNempStr,
        "-o" => TsOptSet,
        "-v" => TsVarSet,
        "-R" => TsRefVar,
        _ => Illegal,
    }
}

/// testBinaryOp of lexer.go: the binary operator of a word of a test, as a token, or [`Token::Illegal`].
pub(crate) fn test_binary_op(val: &str) -> Token {
    use Token::*;
    match val {
        "=" => Assgn,
        "==" => Equal,
        "!=" => Nequal,
        "=~" => TsReMatch,
        "-nt" => TsNewer,
        "-ot" => TsOlder,
        "-ef" => TsDevIno,
        "-eq" => TsEql,
        "-ne" => TsNeq,
        "-le" => TsLeq,
        "-ge" => TsGeq,
        "-lt" => TsLss,
        "-gt" => TsGtr,
        _ => Illegal,
    }
}

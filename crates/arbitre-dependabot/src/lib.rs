//! Internal crate of [arbitre](https://github.com/jdx/arbitre): Dependabot configuration, action metadata (action.yml) and the Actions lock file.
//!
//! It has no stability promise: everything here may change in any release.
//!
//! - [`ast`] and [`parse`]: the syntax tree of `.github/dependabot.yml` and its parser (dependabot_ast.go,
//!   dependabot_parse.go), with the messages of v2. The rules which check the configuration are in
//!   arbitre-rules (`dependabot`), the checks of the linter in arbitre.
//! - [`actions_lock`]: the reader of `.github/workflows/actions.lock` (actions_lock.go). The rule `actions-lock` and
//!   `lockPins` of the rule `action` are in arbitre-rules.
//!
//! The metadata of actions (action_file.go, action_graph.go, action_metadata.go) was ported with the parser of
//! workflows (`arbitre_workflow::action`, `arbitre_workflow::graph`) and the rules
//! (`arbitre_rules::support::action_metadata`), which need it first.

pub mod actions_lock;
pub mod ast;
pub mod parse;

pub use actions_lock::ActionsLock;
pub use ast::*;
pub use parse::{DEPENDABOT_SYNTAX_ID, parse_dependabot};

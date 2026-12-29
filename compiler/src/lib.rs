//! Stage 0 compiler for Pelago.
//!
//! This crate is deliberately dependency-free: a language that cares about
//! compile speed should start with a compiler that builds fast.

pub mod api;
pub mod ast;
pub mod ast_print;
pub mod capabilities;
pub mod check;
pub mod cli;
pub mod codes;
pub mod config;
pub mod dap;
pub mod deprecation;
pub mod deps;
pub mod derive;
pub mod diag;
pub mod driver;
pub mod editors;
pub mod embed;
pub mod fmt;
mod followon;
pub mod generator;
pub mod highlight;
pub mod ir;
pub mod keyword;
pub mod lexer;
pub mod link;
pub mod lower;
pub mod lsp;
pub mod meta;
pub mod mircache;
pub mod naming;
pub mod native;
pub mod package;
pub mod parser;
pub mod profile;
pub mod promises;
mod regexdfa;
pub mod regexgen;
pub mod regexunicode;
mod regexunicode_tables;
pub mod resolve;
pub mod runcache;
pub mod selfupdate;
pub mod serve;
pub mod softfloat;
pub mod span;
pub mod testing;
pub mod token;
pub mod typecheck;
pub mod typeconst;
pub mod types;
pub mod values;
pub mod version;
pub mod visit;
pub mod warm;
pub mod yaml;

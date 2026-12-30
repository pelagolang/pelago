//! The code of every compile error and warning.
//!
//! One code per kind of mistake, not per call site. The first two digits say which stage it belongs
//! to: 01 syntax, 02 names, 03 types, 04 interfaces and `switch`, 05 ownership, 06 promises,
//! 07 packages and `meta`. A code is never renumbered or reused. Notes about features that are not
//! built yet have none.
//!
//! Each code has a page in `docs/errors/` (`pelago explain` prints it) with a program that reports
//! it and the same program fixed; `tests/error_pages.rs` runs both.

macro_rules! codes {
    ($($name:ident = $code:literal, $title:literal;)*) => {
        /// What kind of mistake a diagnostic reports.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code {
            $(#[doc = $title] $name,)*
        }

        impl Code {
            /// Every code, in the order of its number.
            pub const ALL: &'static [Code] = &[$(Code::$name,)*];

            /// The code with this number, in either case.
            pub fn parse(number: &str) -> Option<Code> {
                Code::ALL
                    .iter()
                    .copied()
                    .find(|c| c.as_str().eq_ignore_ascii_case(number))
            }

            /// What the code means, with a program that fails and the same one fixed (Markdown).
            pub const fn page(self) -> &'static str {
                match self {
                    $(Code::$name => include_str!(concat!("../../docs/errors/", $code, ".md")),)*
                }
            }

            /// The number as it is printed: `E0201`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Code::$name => $code,)*
                }
            }

            /// A few words saying what the code means.
            pub const fn title(self) -> &'static str {
                match self {
                    $(Code::$name => $title,)*
                }
            }
        }
    };
}

codes! {
    UnexpectedCharacter = "E0101", "a character that means nothing here";
    UnterminatedText = "E0102", "a string or interpolation that is never closed";
    BadComment = "E0103", "a comment that is not written the Pelago way or never closed";
    BadLiteral = "E0104", "a malformed character, number or escape";
    StrayHash = "E0105", "a `#` that starts nothing";
    SourceTooLarge = "E0106", "source that is too large or nested too deeply";
    ExpectedSyntax = "E0110", "something else was expected here";
    ForeignKeyword = "E0111", "a word from another language";
    ReservedWord = "E0112", "a word reserved for later";
    BadFormatSpec = "E0113", "a bad format inside `#( )`";
    BadPatternForm = "E0114", "a pattern that is written wrongly";
    AsyncOutsideAsync = "E0115", "`async` or `await` where it cannot go";
    DuplicateLabel = "E0116", "a loop label already in use";
    BadForHeader = "E0117", "a `for` header that is written wrongly";
    ForeignConvention = "E0118", "a calling convention other than `\"C\"`";
    RepeatedMode = "E0119", "an access mode written twice";
    BadModifier = "E0120", "a modifier or access mode where it does not apply";
    RefutableBinding = "E0121", "a declaration whose pattern can fail to match";
    BadForeignDecl = "E0122", "an `ext` declaration that breaks the rules of C";
    BadExport = "E0123", "a wrong `@export`";
    BadAttributeUse = "E0124", "an attribute in the wrong place or with wrong arguments";
    BadParameterList = "E0125", "a parameter list that is written wrongly";
    BadSpecialMethod = "E0126", "a wrong `init` or `deinit`";
    MissingBody = "E0127", "a body that is missing or must not be there";
    MissingValue = "E0128", "a variable without a value";
    JumpOutsideLoop = "E0129", "`break`, `continue` or `become` where it cannot go";
    BadDefer = "E0130", "something `defer` cannot do";
    NotAssignable = "E0131", "a target that cannot be assigned to";
    BadArms = "E0132", "arms of a `switch` or `select` that are written wrongly";
    FieldsNotAllowed = "E0133", "fields where there can be none";

    UnknownName = "E0201", "a name that cannot be found";
    DuplicateDefinition = "E0202", "a name defined twice";
    AmbiguousName = "E0203", "a name that could mean two things";
    NotAType = "E0204", "something used as a type that is not one";
    NotAValue = "E0205", "something used as a value that is not one";
    PrivateMember = "E0206", "a private name used from outside";
    UnknownMember = "E0207", "a module or type has no such member";
    SelfOutsideType = "E0208", "`self`, `Self` or `super` where there is none";
    OuterVariable = "E0209", "a nested `fn` using a variable of the outer function";
    BadImport = "E0210", "an import that does not work";
    ModuleNameMismatch = "E0211", "a `mod` line that differs from the file name";
    UnknownAttribute = "E0212", "an attribute nobody knows";

    TypeMismatch = "E0301", "a value of another type than expected";
    NotInterpolable = "E0302", "a value that cannot be shown this way";
    NotCopyable = "E0303", "`copy` of a value that cannot be copied";
    OperatorNotSupported = "E0304", "an operator used on a type that lacks it";
    NotComparable = "E0305", "values that cannot be compared or ordered";
    NumberTooLarge = "E0306", "a number that does not fit";
    UnknownField = "E0307", "a field that does not exist";
    UnknownMethod = "E0308", "a method that does not exist";
    MethodNotCalled = "E0309", "a method or function used without calling it";
    WrongArgumentCount = "E0310", "too many or too few arguments";
    BadArgumentName = "E0311", "an unknown, repeated or unwanted argument name";
    MissingCallMark = "E0312", "an argument or receiver without `inout`, `sink`, `!` or `!!`";
    ExtraCallMark = "E0313", "a `!`, `!!`, `inout` or `sink` that is not needed";
    NotAPlace = "E0314", "a temporary value where a variable is needed";
    NotCallable = "E0315", "a value that cannot be called";
    CannotConstruct = "E0316", "a type that cannot be built this way";
    MissingField = "E0317", "fields left out when building a value";
    BadTypeArguments = "E0318", "the wrong number of type arguments";
    CannotInferEnum = "E0319", "a case whose enum cannot be told";
    UnknownCase = "E0320", "an enum without this case";
    BadCasePayload = "E0321", "a case given the wrong values";
    NotAnOption = "E0322", "an option or result operator on another type";
    BadTryTarget = "E0323", "`?` in a function that cannot pass the failure on";
    NotAList = "E0324", "`...` or a list pattern on a value that is not a list";
    NotIterable = "E0325", "a value that cannot be looped over";
    NotIndexable = "E0326", "a value that cannot be indexed";
    OutOfRange = "E0327", "a position that does not exist";
    BadBraid = "E0328", "a braid used in a way its shape does not allow";
    BadConversion = "E0329", "a conversion that cannot work";
    UnsafeNeeded = "E0330", "something that needs `unsafe`";
    NotAtCompileTime = "E0331", "something compile-time code cannot do";
    GuardFallsThrough = "E0332", "a `guard` whose `else` block does not leave";
    MissingResultValue = "E0333", "a value missing or not allowed in `return`, `yield`, `break` or `if`";
    BadGenerator = "E0334", "`yield` or `become` where a generator rule forbids it";
    ClosureMismatch = "E0335", "a closure that differs from the function type expected";
    BadMain = "E0336", "a `main` with the wrong signature";
    ViewNotStorable = "E0337", "a view or function value stored where it would outlive its source";
    BadBitField = "E0338", "a bit field used as if it had an address";
    BadCLayout = "E0339", "a `@c struct`, bit field or `@union` that C cannot have";
    BadForeignType = "E0340", "a type that cannot cross to C";
    InfiniteType = "E0341", "a type that contains itself without a `box`";
    CannotInferType = "E0342", "a type that cannot be worked out";
    BadTypeForm = "E0343", "a built-in or generic type written wrongly";
    BadEmbed = "E0344", "a file that cannot be embedded";
    BadAsm = "E0345", "a mistake in an `asm` block";
    BadLanes = "E0346", "a `lanes` type or operation that does not exist";

    MissingCases = "E0401", "a `switch` or pattern that does not cover everything";
    ImpossiblePattern = "E0402", "a pattern that can never match this value";
    AlternativeBindings = "E0403", "alternatives of a `case` that bind differently";
    IncompletePattern = "E0404", "a pattern that leaves fields out";
    UnmetBound = "E0405", "a type that lacks what a type parameter needs";
    ForeignImpl = "E0406", "an `impl` or method for a type of another package";
    MissingInterfaceMethod = "E0407", "an interface that is not fully provided";
    InterfaceMismatch = "E0408", "a method that differs from the interface";
    BadOperatorImpl = "E0409", "an operator interface implemented or bounded wrongly";
    BadInheritance = "E0410", "a type that cannot be extended this way";
    BadOverride = "E0411", "an `override` that breaks the rules";
    AbstractInstance = "E0412", "an `abstract` type created directly";

    UseAfterMove = "E0501", "a value used after it was moved";
    StaleView = "E0502", "a view used after its source changed or moved";
    EscapingView = "E0503", "a view that would outlive what it points to";
    LinearNotConsumed = "E0504", "a `linear` value that is not consumed";
    LinearRestriction = "E0505", "a `linear` value where it cannot be";
    ChangedWhileLooping = "E0506", "a list changed while a loop goes over it";
    MoveOfUnowned = "E0507", "moving out a value that is not owned here";
    ReadOnly = "E0508", "changing something that is read-only";
    ClosureCapture = "E0509", "a closure that needs a different capture";
    CalledTwice = "E0510", "a once-only closure used where it could run twice";
    BecomeLocal = "E0511", "`become` with something that would be gone";
    SharedAcrossThreads = "E0512", "data that threads cannot share this way";
    ExclusiveAccess = "E0513", "a value used and changed by the same call";
    WindowResize = "E0514", "changing the length of a window or fixed array";
    ModuleValueMoved = "E0515", "giving away a value that belongs to a module";
    ModuleVarShared = "E0516", "a module `var` that threads would share";
    WorkersInDependency = "E0517", "a dependency calling `workers`";
    ClosureOutlives = "E0518", "a closure that outlives its function but uses a variable in place";

    LeafBroken = "E0601", "a `@leaf` function that makes a call or keeps a stack slot";
    CheckfreeBroken = "E0602", "a `@checkfree` function that keeps an index test";
    InlineAlwaysBroken = "E0603", "an `@inline_always` function with a call left to it";
    NoallocBroken = "E0604", "a `@noalloc` function that can allocate or free";
    NowaitBroken = "E0605", "a `@nowait` function that can sleep, block or yield";
    PureBroken = "E0606", "a `@pure` function that reaches the outside world or shared state";

    MetaCondition = "E0701", "a `meta if` condition that cannot be decided";
    MetaError = "E0702", "an error raised by compile-time code";
    CannotDerive = "E0703", "a `derive` that cannot work for this type";
    BadRegex = "E0704", "a `@regex` pattern that cannot work";
    BadRegexStruct = "E0705", "a `@regex` struct that does not fit its pattern";
    CannotExport = "E0706", "something that cannot be exported to C";
    Deprecated = "W0201", "a use of a deprecated name";
    DeprecatedComment = "W0202", "`@deprecated` written in a comment, where it does nothing";
    UnusedAllow = "W0203", "a `pelago.yaml` setting that does nothing";
    UnreachableCase = "W0401", "a case that can never match";
    MetaNote = "W0701", "a note printed by compile-time code";
    RegexBudget = "W0702", "a `@regex` pattern that needs the budgeted search";
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_unique_well_formed_and_in_order() {
        for c in Code::ALL {
            let s = c.as_str();
            assert_eq!(s.len(), 5, "{s}");
            assert!(s.starts_with('E') || s.starts_with('W'), "{s}");
            assert!(s[1..].bytes().all(|b| b.is_ascii_digit()), "{s}");
        }
        for letter in ['E', 'W'] {
            let numbers: Vec<&str> = Code::ALL
                .iter()
                .map(|c| c.as_str())
                .filter(|s| s.starts_with(letter))
                .collect();
            assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{numbers:?}");
        }
    }

    #[test]
    fn a_mistake_found_while_lowering_keeps_its_code() {
        use crate::package::ModuleId;
        use crate::span::Span;
        let msg = crate::lower::mistake(Code::ClosureOutlives, "gone");
        let d = crate::lower::fail_diag(ModuleId(0), Span::new(0, 0), &msg, "f");
        assert_eq!(d.head(), "error[E0518]");
        assert_eq!(d.message, "gone");
        let d = crate::lower::fail_diag(ModuleId(0), Span::new(0, 0), "soa", "f");
        assert_eq!(d.head(), "note");
    }
}

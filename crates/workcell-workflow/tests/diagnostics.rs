//! Each diagnostic points at the right place, and locating changes nothing about what is
//! accepted. Lines and columns here are counted by hand from the YAML.

use std::collections::BTreeSet;

use workcell_workflow::{
    Diagnostic, Problem, ValidateError, WorkflowError, check_workflow, parse_workflow,
    parse_workflow_located, validate,
};

/// A whole document: the header on lines 1 and 2, the given text from line 3.
macro_rules! tasks {
    ($($line:expr),+ $(,)?) => {
        concat!(
            "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\n",
            "do:\n",
            $($line),+
        )
    };
}

/// An agent task whose `with` mapping is on line 5; `$with` starts at column 15.
macro_rules! call {
    ($with:literal) => {
        tasks!(
            "  - a:\n",
            "      call: agent-session:1.0.0@default\n",
            "      with: { ",
            $with,
            " }\n",
        )
    };
}

/// A `for` task whose `for` mapping is on line 4; `$spec` starts at column 14.
macro_rules! for_loop {
    ($spec:literal) => {
        tasks!(
            "  - l:\n",
            "      for: { ",
            $spec,
            " }\n",
            "      do: [ { s: { set: { y: 1 } } } ]\n",
        )
    };
}

struct Case {
    variant: &'static str,
    yaml: &'static str,
    line: usize,
    column: usize,
    /// The text the span covers.
    text: &'static str,
    address: Option<&'static str>,
    /// The display without the position.
    message: &'static str,
}

const fn case(
    variant: &'static str,
    yaml: &'static str,
    (line, column, text): (usize, usize, &'static str),
    address: Option<&'static str>,
    message: &'static str,
) -> Case {
    Case {
        variant,
        yaml,
        line,
        column,
        text,
        address,
        message,
    }
}

const A: Option<&str> = Some("/do/a");
const L: Option<&str> = Some("/do/l");
const INVALID: &str = "InvalidValue";
const OUTSIDE: &str = "OutsideSubset";
const UNKNOWN: &str = "UnknownField";
const MISSING: &str = "MissingField";
const WRONG: &str = "WrongType";
const EXPR: &str = "BadExpression";
const DUPLICATE: &str = "DuplicateName";
const LOOP: &str = "LoopVariable";
const NOT_YET: &str = "NotExecutableYet";
const BACKWARD: &str = "BackwardJump";
const WAIT: &str = "BadWaitDuration";
const TIMEOUT: &str = "BadRunTimeout";
const ZERO: &str = "ZeroRunTimeout";
const DELAY: &str = "BadRetryDelay";
const YAML: &str = "Yaml";

/// One per place in the parser that refuses a value.
const INVALID_VALUES: &[Case] = &[
    case(
        INVALID,
        tasks!("  - a: { set: { x: 1 }, if: '' }\n"),
        (3, 29, "''"),
        A,
        "/do/0/a/if: must not be empty",
    ),
    case(
        INVALID,
        tasks!("  - a: { wait: { seconds: -1 } }\n"),
        (3, 27, "-1"),
        A,
        "/do/0/a/wait/seconds: must be a non-negative whole number",
    ),
    case(
        INVALID,
        "document: { dsl: '2.0.0', namespace: n, name: w, version: '1.0.0' }\ndo: []\n",
        (1, 18, "'2.0.0'"),
        None,
        "/document/dsl: unsupported DSL version `2.0.0`; Workcell accepts 1.x versions such as 1.0.0",
    ),
    case(
        INVALID,
        tasks!("  - a: { set: { x: 1 }, output: { as: 'hi' } }\n"),
        (3, 39, "'hi'"),
        A,
        "/do/0/a/output/as: must be a `${ ... }` expression, a mapping or a list; a plain string would replace the data with that text (write `${ \"hi\" }` to do that on purpose)",
    ),
    case(
        INVALID,
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo: []\n",
        (2, 5, "[]"),
        None,
        "/do: task list must not be empty",
    ),
    case(
        INVALID,
        tasks!("  - a: { do: [] }\n"),
        (3, 14, "[]"),
        A,
        "/do/0/a/do: task list must not be empty",
    ),
    case(
        INVALID,
        tasks!("  - a: { set: { x: 1 } }\n", "    b: { set: { x: 1 } }\n"),
        (3, 5, "a: { set: { x: 1 } }\n    b: { set: { x: 1 } }"),
        None,
        "/do/0: each task must be a mapping with exactly one key, the task name",
    ),
    case(
        INVALID,
        tasks!("  - outer: { do: [ { } ] }\n"),
        (3, 20, "{ }"),
        Some("/do/outer"),
        "/do/0/outer/do/0: each task must be a mapping with exactly one key, the task name",
    ),
    case(
        INVALID,
        tasks!("  - '': { set: { x: 1 } }\n"),
        (3, 5, "''"),
        None,
        "/do/0: task name must not be empty",
    ),
    case(
        INVALID,
        tasks!("  - a: { set: { x: 1 }, then: zz }\n"),
        (3, 31, "zz"),
        A,
        "/do/0/a/then: `then` target `zz` is not a task in the same task list",
    ),
    case(
        INVALID,
        tasks!("  - a: { switch: [ { c: { then: zz } } ] }\n"),
        (3, 33, "zz"),
        A,
        "/do/0/a/switch/0/c/then: `then` target `zz` is not a task in the same task list",
    ),
    case(
        INVALID,
        tasks!("  - a: { if: '${ true }' }\n"),
        (3, 8, "{ if: '${ true }' }"),
        A,
        "/do/0/a: task has no kind; use one of call, do, fork, for, switch, set, listen, wait, try or run",
    ),
    case(
        INVALID,
        tasks!("  - a: { set: { x: 1 }, wait: PT1S }\n"),
        (3, 8, "{ set: { x: 1 }, wait: PT1S }"),
        A,
        "/do/0/a: task mixes several kinds (set, wait); a task has exactly one",
    ),
    case(
        INVALID,
        call!("agent: x, prompt: p, cwd: /w, session: '${ 1 }'"),
        (5, 54, "'${ 1 }'"),
        A,
        "/do/0/a/with/session: must be a literal; expressions are not supported here",
    ),
    case(
        INVALID,
        call!("agent: '${ 1 }', prompt: p, cwd: /w"),
        (5, 22, "'${ 1 }'"),
        A,
        "/do/0/a/with/agent: must be a literal; expressions are not supported here",
    ),
    case(
        INVALID,
        call!("agent: x, prompt: p, cwd: /w, result: xml"),
        (5, 53, "xml"),
        A,
        "/do/0/a/with/result: unknown result format `xml`; only `json` is supported",
    ),
    case(
        INVALID,
        call!("agent: x, prompt: p, cwd: /w, permissions: { sing: allow }"),
        (5, 60, "sing"),
        A,
        "/do/0/a/with/permissions/sing: unknown tool-call kind `sing`; known kinds are read, search, edit, delete, move, execute, fetch, think, other",
    ),
    case(
        INVALID,
        call!("agent: x, prompt: p, cwd: /w, permissions: { read: maybe }"),
        (5, 66, "maybe"),
        A,
        "/do/0/a/with/permissions/read: unknown action `maybe`; use allow, ask or deny",
    ),
    case(
        INVALID,
        tasks!("  - a: { call: agent-session, with: {} }\n"),
        (3, 16, "agent-session"),
        A,
        "/do/0/a/call: bad call name `agent-session`; expected `agent-session:<major>.<minor>.<patch>@default`",
    ),
    case(
        INVALID,
        tasks!("  - a: { call: agent-session:1.0.0@other, with: {} }\n"),
        (3, 16, "agent-session:1.0.0@other"),
        A,
        "/do/0/a/call: unknown catalog `other`; expected `agent-session:<major>.<minor>.<patch>@default`",
    ),
    case(
        INVALID,
        tasks!("  - a: { call: agent-session:1.0@default, with: {} }\n"),
        (3, 16, "agent-session:1.0@default"),
        A,
        "/do/0/a/call: bad function version `1.0`; expected `agent-session:<major>.<minor>.<patch>@default`",
    ),
    case(
        INVALID,
        tasks!("  - a: { run: { shell: { command: '${ 1 }' } } }\n"),
        (3, 35, "'${ 1 }'"),
        A,
        "/do/0/a/run/shell/command: must be a literal script, not a `${ ... }` expression, because run values must never become script text; pass them in `environment` or `arguments`",
    ),
    case(
        INVALID,
        tasks!("  - a: { run: { shell: { command: x, environment: { A-B: v } } } }\n"),
        (3, 53, "A-B"),
        A,
        "/do/0/a/run/shell/environment/A-B: `A-B` is not an environment variable name (a letter or underscore, then letters, digits or underscores)",
    ),
    case(
        INVALID,
        tasks!("  - a: { run: { shell: { command: x } }, metadata: { nonZeroExit: ignore } }\n"),
        (3, 67, "ignore"),
        A,
        "/do/0/a/metadata/nonZeroExit: unknown `nonZeroExit` value `ignore`; use fail or result",
    ),
    case(
        INVALID,
        tasks!("  - a: { run: { shell: { command: x } }, metadata: { profile: agent } }\n"),
        (3, 63, "agent"),
        A,
        "/do/0/a/metadata/profile: unknown `profile` value `agent`; use workspace or forge-git",
    ),
    case(
        INVALID,
        tasks!("  - a: { switch: [] }\n"),
        (3, 18, "[]"),
        A,
        "/do/0/a/switch: switch must have at least one case",
    ),
    case(
        INVALID,
        tasks!("  - a: { switch: [ {} ] }\n"),
        (3, 20, "{}"),
        A,
        "/do/0/a/switch/0: each switch case must be a mapping with exactly one key, the case name",
    ),
    case(
        INVALID,
        tasks!("  - a: { switch: [ { c: { then: end } }, { d: { then: end } } ] }\n"),
        (3, 47, "{ then: end }"),
        A,
        "/do/0/a/switch/1/d: at most one switch case may omit `when` (the default case)",
    ),
    case(
        INVALID,
        tasks!("  - a: { set: hello }\n"),
        (3, 15, "hello"),
        A,
        "/do/0/a/set: must be a mapping or a `${ ... }` expression",
    ),
    case(
        INVALID,
        tasks!("  - a: { wait: 5s }\n"),
        (3, 16, "5s"),
        A,
        "/do/0/a/wait: `5s` is not an ISO 8601 duration: it must start with `P`",
    ),
    case(
        INVALID,
        tasks!("  - a: { wait: {} }\n"),
        (3, 16, "{}"),
        A,
        "/do/0/a/wait: duration must set at least one of days, hours, minutes, seconds, milliseconds",
    ),
    case(
        INVALID,
        tasks!("  - a: { try: [ { s: { set: { y: 1 } } } ], catch: {} }\n"),
        (3, 52, "{}"),
        A,
        "/do/0/a/catch: catch must have `retry`, `do`, or both",
    ),
    case(
        INVALID,
        tasks!(
            "  - a:\n",
            "      try: [ { s: { set: { y: 1 } } } ]\n",
            "      catch: { retry: { limit: { attempt: { count: 0 } } } }\n",
        ),
        (5, 52, "0"),
        A,
        "/do/0/a/catch/retry/limit/attempt/count: retry count must be a positive whole number",
    ),
];

const OUTSIDE_SUBSET: &[Case] = &[
    case(
        OUTSIDE,
        tasks!("  - a: { emit: {} }\n"),
        (3, 10, "emit"),
        A,
        "/do/0/a/emit: task kind `emit` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!("  - a: { call: http }\n"),
        (3, 16, "http"),
        A,
        "/do/0/a/call: call `http` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!("  - a: { set: { x: 1 } }\n", "use: {}\n"),
        (4, 1, "use"),
        None,
        "/use: `use` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        "document: { dsl: '1.0.0', metadata: {}, namespace: n, name: w, version: '1.0.0' }\ndo: []\n",
        (1, 27, "metadata"),
        None,
        "/document/metadata: `metadata` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!("  - a: { set: { x: 1 }, timeout: PT1S }\n"),
        (3, 25, "timeout"),
        A,
        "/do/0/a/timeout: `timeout` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!("  - a: { fork: { compete: true, branches: [] } }\n"),
        (3, 18, "compete"),
        A,
        "/do/0/a/fork/compete: `compete` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!("  - a: { listen: { to: { any: [] } } }\n"),
        (3, 26, "any"),
        A,
        "/do/0/a/listen/to/any: `any` is outside the Workcell workflow subset and is not supported",
    ),
    case(
        OUTSIDE,
        tasks!(
            "  - a:\n",
            "      try: [ { s: { set: { y: 1 } } } ]\n",
            "      catch: { errors: {} }\n",
        ),
        (5, 16, "errors"),
        A,
        "/do/0/a/catch/errors: `errors` is outside the Workcell workflow subset and is not supported",
    ),
];

const FIELDS_AND_TYPES: &[Case] = &[
    case(
        UNKNOWN,
        tasks!("  - a: { set: { x: 1 }, sett: 2 }\n"),
        (3, 25, "sett"),
        A,
        "/do/0/a/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!("  - a/b~c: { set: { x: 1 }, sett: 2 }\n"),
        (3, 29, "sett"),
        Some("/do/a~1b~0c"),
        "/do/0/a/b~c/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!("  - å😀é: { set: { x: 1 }, sett: 2 }\n"),
        (3, 27, "sett"),
        Some("/do/å😀é"),
        "/do/0/å😀é/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\r\ndo:\r\n  - a:\r\n      set: { x: 1 }\r\n      sett: 2\r\n",
        (5, 7, "sett"),
        A,
        "/do/0/a/sett: unknown field `sett`",
    ),
    // Nested in each kind of task list.
    case(
        UNKNOWN,
        tasks!(
            "  - g:\n",
            "      do:\n",
            "        - t:\n",
            "            set: { x: 1 }\n",
            "            sett: 2\n",
        ),
        (7, 13, "sett"),
        Some("/do/g/do/t"),
        "/do/0/g/do/0/t/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!(
            "  - l:\n",
            "      for: { each: x, in: '${ [1] }' }\n",
            "      do:\n",
            "        - t: { set: { x: 1 }, sett: 2 }\n",
        ),
        (6, 31, "sett"),
        Some("/do/l/do/t"),
        "/do/0/l/do/0/t/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!(
            "  - r:\n",
            "      try:\n",
            "        - t: { set: { x: 1 }, sett: 2 }\n",
            "      catch: { retry: { limit: { attempt: { count: 1 } } } }\n",
        ),
        (5, 31, "sett"),
        Some("/do/r/try/t"),
        "/do/0/r/try/0/t/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!(
            "  - r:\n",
            "      try: [ { s: { set: { y: 1 } } } ]\n",
            "      catch:\n",
            "        do:\n",
            "          - t: { set: { x: 1 }, sett: 2 }\n",
        ),
        (7, 33, "sett"),
        Some("/do/r/catch/do/t"),
        "/do/0/r/catch/do/0/t/sett: unknown field `sett`",
    ),
    case(
        UNKNOWN,
        tasks!(
            "  - f:\n",
            "      fork:\n",
            "        branches:\n",
            "          - t: { set: { x: 1 }, sett: 2 }\n",
        ),
        (6, 33, "sett"),
        Some("/do/f/fork/branches/t"),
        "/do/0/f/fork/branches/0/t/sett: unknown field `sett`",
    ),
    case(
        MISSING,
        tasks!("  - a: { call: 'agent-session:1.0.0@default' }\n"),
        (3, 5, "a"),
        A,
        "/do/0/a: missing required field `with`",
    ),
    case(
        MISSING,
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\n",
        (1, 1, ""),
        None,
        ": missing required field `do`",
    ),
    case(
        MISSING,
        tasks!("  - a: { switch: [ { c: { when: '${ true }' } } ] }\n"),
        (3, 22, "c"),
        A,
        "/do/0/a/switch/0/c: missing required field `then`",
    ),
    case(
        MISSING,
        tasks!("  - a: { run: {} }\n"),
        (3, 10, "run"),
        A,
        "/do/0/a/run: missing required field `shell`",
    ),
    case(
        WRONG,
        "[]\n",
        (1, 1, "[]"),
        None,
        ": expected a mapping, found a list",
    ),
    case(
        WRONG,
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo: {}\n",
        (2, 5, "{}"),
        None,
        "/do: expected a list, found a mapping",
    ),
    case(
        WRONG,
        tasks!("  - a: { set: }\n"),
        (3, 14, ""),
        A,
        "/do/0/a/set: expected a mapping or a `${ ... }` expression, found null",
    ),
    case(
        WRONG,
        tasks!("  - a:\n", "      set:\n"),
        (4, 11, ""),
        A,
        "/do/0/a/set: expected a mapping or a `${ ... }` expression, found null",
    ),
    case(
        WRONG,
        tasks!("  - a: { set: { x: 1 }, if: 3 }\n"),
        (3, 29, "3"),
        A,
        "/do/0/a/if: expected a string, found a number",
    ),
    case(
        DUPLICATE,
        tasks!("  - a: { set: { x: 1 } }\n", "  - a: { set: { x: 1 } }\n"),
        (4, 5, "a"),
        A,
        "/do/1/a: duplicate task name `a` in this task list",
    ),
    case(
        DUPLICATE,
        tasks!(
            "  - a: { switch: [ { c: { then: end } }, { c: { then: end, when: '${ true }' } } ] }\n"
        ),
        (3, 44, "c"),
        A,
        "/do/0/a/switch/1/c: duplicate task name `c` in this task list",
    ),
    case(
        LOOP,
        for_loop!("each: 1x, in: '${ [1] }'"),
        (4, 20, "1x"),
        L,
        "/do/0/l/for/each: loop variable `1x` of task `l` is not a plain identifier (a letter or underscore, then letters, digits or underscores)",
    ),
    case(
        LOOP,
        for_loop!("each: x, at: input, in: '${ [1] }'"),
        (4, 27, "input"),
        L,
        "/do/0/l/for/at: loop variable `input` of task `l` is a built-in variable name",
    ),
    case(
        LOOP,
        for_loop!("each: i, at: i, in: '${ [1] }'"),
        (4, 27, "i"),
        L,
        "/do/0/l/for/at: loop variable `i` of task `l` is also the `each` name",
    ),
    // `at` is not written: the clash is in `each`.
    case(
        LOOP,
        for_loop!("each: index, in: '${ [1] }'"),
        (4, 20, "index"),
        L,
        "/do/0/l/for/at: loop variable `index` of task `l` is also the `each` name",
    ),
];

/// One per place in the parser that refuses an expression.
const BAD_EXPRESSIONS: &[Case] = &[
    case(
        EXPR,
        tasks!("  - a: { set: { x: { y: [ 1, '${ nope }' ] } } }\n"),
        (3, 30, "'${ nope }'"),
        A,
        "/do/0/a/set: bad expression in `set` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: 'a ${ 1 }' }\n"),
        (3, 15, "'a ${ 1 }'"),
        A,
        "/do/0/a/set: bad expression in `set` of a: embedded expressions are not supported: \"a ${ 1 }\"; make the whole string an expression, for example `${ \"text \\(.field)\" }`",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: '${ nope }' }\n"),
        (3, 15, "'${ nope }'"),
        A,
        "/do/0/a/set: bad expression in `set` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: { x: 1 }, input: { from: '${ nope }' } }\n"),
        (3, 40, "'${ nope }'"),
        A,
        "/do/0/a/input/from: bad expression in `input.from` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: { x: 1 }, output: { as: 'a ${ 1 }' } }\n"),
        (3, 39, "'a ${ 1 }'"),
        A,
        "/do/0/a/output/as: bad expression in `output.as` of a: embedded expressions are not supported: \"a ${ 1 }\"; make the whole string an expression, for example `${ \"text \\(.field)\" }`",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: { x: 1 }, export: { as: { k: '${ nope }' } } }\n"),
        (3, 44, "'${ nope }'"),
        A,
        "/do/0/a/export/as: bad expression in `export.as` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!(
            "  - a: { set: { x: 1 } }\n",
            "input: { from: '${ nope }' }\n"
        ),
        (4, 16, "'${ nope }'"),
        None,
        "/input/from: bad expression in `input.from` of workflow: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!(
            "  - a: { set: { x: 1 } }\n",
            "output: { as: '${ nope }' }\n"
        ),
        (4, 15, "'${ nope }'"),
        None,
        "/output/as: bad expression in `output.as` of workflow: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { set: { x: 1 }, if: 'true' }\n"),
        (3, 29, "'true'"),
        A,
        "/do/0/a/if: bad expression in `if` of a: condition \"true\" must be a `${ ... }` expression",
    ),
    case(
        EXPR,
        call!("agent: x, prompt: 'a ${ 1 }', cwd: /w"),
        (5, 33, "'a ${ 1 }'"),
        A,
        "/do/0/a/with/prompt: bad expression in `with.prompt` of a: embedded expressions are not supported: \"a ${ 1 }\"; make the whole string an expression, for example `${ \"text \\(.field)\" }`",
    ),
    case(
        EXPR,
        call!("agent: x, prompt: '${ nope }', cwd: /w"),
        (5, 33, "'${ nope }'"),
        A,
        "/do/0/a/with/prompt: bad expression in `with.prompt` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        call!("agent: x, prompt: p, cwd: '${ nope }'"),
        (5, 41, "'${ nope }'"),
        A,
        "/do/0/a/with/cwd: bad expression in `with.cwd` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!(
            "  - a:\n",
            "      call: agent-session:1.0.0@default\n",
            "      with:\n",
            "        agent: x\n",
            "        cwd: /w\n",
            "        prompt: |\n",
            "          Refine: ${ .ask }\n",
        ),
        (9, 11, "Refine: ${ .ask }"),
        A,
        "/do/0/a/with/prompt: bad expression in `with.prompt` of a: embedded expressions are not supported: \"Refine: ${ .ask }\\n\"; make the whole string an expression, for example `${ \"text \\(.field)\" }`",
    ),
    case(
        EXPR,
        tasks!("  - a: { run: { shell: { command: x, arguments: [ ok, '${ nope }' ] } } }\n"),
        (3, 55, "'${ nope }'"),
        A,
        "/do/0/a/run/shell/arguments/1: bad expression in `run.shell.arguments` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { run: { shell: { command: x, environment: { A: '${ nope }' } } } }\n"),
        (3, 56, "'${ nope }'"),
        A,
        "/do/0/a/run/shell/environment/A: bad expression in `run.shell.environment` of a: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        for_loop!("each: x, in: '${ nope }'"),
        (4, 27, "'${ nope }'"),
        L,
        "/do/0/l/for/in: bad expression in `for.in` of l: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!(
            "  - l:\n",
            "      for: { each: x, in: '${ [1] }' }\n",
            "      while: '${ nope }'\n",
            "      do: [ { s: { set: { y: 1 } } } ]\n",
        ),
        (5, 14, "'${ nope }'"),
        L,
        "/do/0/l/while: bad expression in `while` of l: invalid expression `nope`: undefined filter nope/0",
    ),
    case(
        EXPR,
        tasks!("  - a: { switch: [ { c: { when: '${ nope }', then: end } } ] }\n"),
        (3, 33, "'${ nope }'"),
        A,
        "/do/0/a/switch/0/c/when: bad expression in `when` of c: invalid expression `nope`: undefined filter nope/0",
    ),
];

const STATIC_CHECKS: &[Case] = &[
    case(
        NOT_YET,
        tasks!("  - a: { fork: { branches: [ { b: { set: { x: 1 } } } ] } }\n"),
        (3, 10, "fork"),
        A,
        "/do/0/a: `fork` is not executable yet",
    ),
    case(
        NOT_YET,
        tasks!("  - a: { listen: { to: { one: { with: { type: t } } } } }\n"),
        (3, 10, "listen"),
        A,
        "/do/0/a: `listen` is not executable yet",
    ),
    case(
        NOT_YET,
        tasks!("  - a: { switch: [ { c: { then: end } } ], input: { from: {} } }\n"),
        (3, 44, "input"),
        A,
        "/do/0/a: `input`, `output` or `export` on a switch task is not executable yet",
    ),
    case(
        NOT_YET,
        tasks!("  - a: { switch: [ { c: { then: end } } ], output: { as: {} } }\n"),
        (3, 44, "output"),
        A,
        "/do/0/a: `input`, `output` or `export` on a switch task is not executable yet",
    ),
    case(
        NOT_YET,
        tasks!("  - a: { switch: [ { c: { then: end } } ], export: { as: {} } }\n"),
        (3, 44, "export"),
        A,
        "/do/0/a: `input`, `output` or `export` on a switch task is not executable yet",
    ),
    case(
        BACKWARD,
        tasks!("  - a: { set: { x: 1 }, then: a }\n"),
        (3, 31, "a"),
        A,
        "/do/0/a: `then: a` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        BACKWARD,
        tasks!(
            "  - a: { set: { x: 1 } }\n",
            "  - b: { switch: [ { c: { then: a } } ] }\n"
        ),
        (4, 33, "a"),
        Some("/do/b"),
        "/do/1/b: `then: a` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        BACKWARD,
        tasks!("  - a: { set: { x: 'åäö€' }, then: a }\n"),
        (3, 36, "a"),
        A,
        "/do/0/a: `then: a` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        BACKWARD,
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\r\ndo:\r\n  - é: { set: { x: 1 }, then: é }\r\n",
        (3, 31, "é"),
        Some("/do/é"),
        "/do/0/é: `then: é` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        BACKWARD,
        tasks!("  - x/~: { set: { x: 1 }, then: x/~ }\n"),
        (3, 33, "x/~"),
        Some("/do/x~1~0"),
        "/do/0/x/~: `then: x/~` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        BACKWARD,
        tasks!(
            "  - r:\n",
            "      try:\n",
            "        - t: { set: { x: 1 }, then: t }\n",
            "      catch: { retry: { limit: { attempt: { count: 1 } } } }\n",
        ),
        (5, 37, "t"),
        Some("/do/r/try/t"),
        "/do/0/r/try/0/do/0/t: `then: t` jumps backward; only a later task in the same list can be a target",
    ),
    case(
        WAIT,
        tasks!("  - a: { wait: { days: 18446744073709551615 } }\n"),
        (3, 16, "{ days: 18446744073709551615 }"),
        A,
        "/do/0/a: `wait` duration: duration is too long to represent",
    ),
    case(
        WAIT,
        tasks!(
            "  - l:\n",
            "      for: { each: x, in: '${ [1] }' }\n",
            "      do:\n",
            "        - t: { wait: { days: 18446744073709551615 } }\n",
        ),
        (6, 22, "{ days: 18446744073709551615 }"),
        Some("/do/l/do/t"),
        "/do/0/l/for/0/do/0/t: `wait` duration: duration is too long to represent",
    ),
    case(
        WAIT,
        tasks!(
            "  - r:\n",
            "      try: [ { s: { set: { y: 1 } } } ]\n",
            "      catch:\n",
            "        do:\n",
            "          - t: { wait: { days: 18446744073709551615 } }\n",
        ),
        (7, 24, "{ days: 18446744073709551615 }"),
        Some("/do/r/catch/do/t"),
        "/do/0/r/catch/do/0/t: `wait` duration: duration is too long to represent",
    ),
    case(
        TIMEOUT,
        tasks!(
            "  - a: { run: { shell: { command: x } }, timeout: { after: { days: 18446744073709551615 } } }\n"
        ),
        (3, 60, "{ days: 18446744073709551615 }"),
        A,
        "/do/0/a: `timeout.after` duration: duration is too long to represent",
    ),
    case(
        ZERO,
        tasks!("  - a: { run: { shell: { command: x } }, timeout: { after: PT0S } }\n"),
        (3, 60, "PT0S"),
        A,
        "/do/0/a: `timeout.after` must be greater than zero",
    ),
    case(
        ZERO,
        tasks!(
            "  - g:\n",
            "      do:\n",
            "        - t:\n",
            "            run:\n",
            "              shell:\n",
            "                command: x\n",
            "            timeout:\n",
            "              after: PT0S\n",
        ),
        (10, 22, "PT0S"),
        Some("/do/g/do/t"),
        "/do/0/g/do/0/t: `timeout.after` must be greater than zero",
    ),
    case(
        DELAY,
        tasks!(
            "  - a:\n",
            "      try: [ { s: { set: { y: 1 } } } ]\n",
            "      catch: { retry: { limit: { attempt: { count: 1 } }, delay: { days: 18446744073709551615 } } }\n",
        ),
        (5, 66, "{ days: 18446744073709551615 }"),
        A,
        "/do/0/a: `catch.retry.delay`: duration is too long to represent",
    ),
];

const ALL: [&[Case]; 5] = [
    INVALID_VALUES,
    OUTSIDE_SUBSET,
    FIELDS_AND_TYPES,
    BAD_EXPRESSIONS,
    STATIC_CHECKS,
];

/// Texts serde-saphyr refuses, with the line and column it should report.
const YAML_ERRORS: [(&str, u64, u64); 2] = [
    // The second `x`.
    (tasks!("  - a: { set: { x: 1, x: 2 } }\n"), 3, 23),
    // `@` is reserved and cannot start a value.
    (
        "document: { dsl: '1.0.0', namespace: n, name: w, version: '1.0.0' }\ndo: @x\n",
        2,
        5,
    ),
];

const FIXTURES: [&str; 4] = [
    include_str!("fixtures/dataflow.yaml"),
    include_str!("fixtures/full.yaml"),
    include_str!("fixtures/minimal.yaml"),
    include_str!("fixtures/nested.yaml"),
];

/// The name of every kind of problem, from one list: `variant`, whose match the compiler holds
/// complete, and `VARIANTS`, which `every_variant_has_a_case` holds against the cases.
macro_rules! variants {
    ($($pattern:pat => $name:expr,)*) => {
        const VARIANTS: &[&str] = &[$($name),*];

        fn variant(problem: &Problem) -> &'static str {
            match problem {
                $($pattern => $name,)*
            }
        }
    };
}

variants! {
    Problem::Workflow(WorkflowError::Yaml { .. }) => YAML,
    Problem::Workflow(WorkflowError::OutsideSubset { .. }) => OUTSIDE,
    Problem::Workflow(WorkflowError::UnknownField { .. }) => UNKNOWN,
    Problem::Workflow(WorkflowError::MissingField { .. }) => MISSING,
    Problem::Workflow(WorkflowError::WrongType { .. }) => WRONG,
    Problem::Workflow(WorkflowError::InvalidValue { .. }) => INVALID,
    Problem::Workflow(WorkflowError::BadExpression { .. }) => EXPR,
    Problem::Workflow(WorkflowError::DuplicateName { .. }) => DUPLICATE,
    Problem::Workflow(WorkflowError::LoopVariable { .. }) => LOOP,
    Problem::Static(ValidateError::NotExecutableYet { .. }) => NOT_YET,
    Problem::Static(ValidateError::BackwardJump { .. }) => BACKWARD,
    Problem::Static(ValidateError::BadWaitDuration { .. }) => WAIT,
    Problem::Static(ValidateError::BadRunTimeout { .. }) => TIMEOUT,
    Problem::Static(ValidateError::ZeroRunTimeout { .. }) => ZERO,
    Problem::Static(ValidateError::BadRetryDelay { .. }) => DELAY,
}

fn covered<'a>(yaml: &'a str, diagnostic: &Diagnostic) -> &'a str {
    let span = diagnostic.span.expect("a span");
    &yaml[span.start.offset..span.end.offset]
}

#[test]
fn each_diagnostic_points_at_its_place() {
    let mut failures = Vec::new();
    for case in ALL.into_iter().flatten() {
        let Err(diagnostic) = check_workflow(case.yaml) else {
            failures.push(format!("accepted: {}", case.yaml));
            continue;
        };
        let got = diagnostic.span.map(|span| {
            let text = &case.yaml[span.start.offset..span.end.offset];
            (span.start.line, span.start.column, text)
        });
        let got = (
            variant(&diagnostic.problem),
            got,
            diagnostic.address.as_ref().map(ToString::to_string),
            diagnostic.to_string(),
        );
        let want = (
            case.variant,
            Some((case.line, case.column, case.text)),
            case.address.map(str::to_owned),
            format!(
                "{} (line {}, column {})",
                case.message, case.line, case.column
            ),
        );
        if got != want {
            failures.push(format!("{}\n want {want:?}\n  got {got:?}", case.yaml));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn a_yaml_error_points_where_its_text_says() {
    for (yaml, line, column) in YAML_ERRORS {
        let diagnostic = check_workflow(yaml).unwrap_err();
        let Problem::Workflow(WorkflowError::Yaml { message, .. }) = &diagnostic.problem else {
            panic!("{diagnostic}");
        };
        assert_eq!(
            diagnostic.to_string(),
            format!("invalid YAML at line {line}, column {column}: {message}")
        );
        let span = diagnostic.span.unwrap();
        assert_eq!(
            (span.start.line as u64, span.start.column as u64),
            (line, column),
            "{diagnostic}"
        );
        assert_eq!(covered(yaml, &diagnostic), "");
        assert_eq!(diagnostic.address, None);
    }
}

#[test]
fn a_text_without_a_node_points_at_its_start() {
    let texts = [
        "",
        "\n\n",
        "# only a comment\n",
        "  # one\r\n\r\n# two",
        "\u{feff}",
        "\u{feff}# c\n",
    ];
    for yaml in texts {
        let diagnostic = check_workflow(yaml).unwrap_err();
        let span = diagnostic.span.expect("a span");
        assert_eq!((span.start.line, span.start.column), (1, 1), "{yaml:?}");
        assert_eq!(span.start, span.end, "{yaml:?}");
        let mark = if yaml.starts_with('\u{feff}') { 3 } else { 0 };
        assert_eq!(span.start.offset, mark, "{yaml:?}");
        assert_eq!(diagnostic.address, None);
    }
}

#[test]
fn every_variant_has_a_case() {
    let mut seen: BTreeSet<&str> = ALL.into_iter().flatten().map(|c| c.variant).collect();
    // `Yaml` has its own cases and test.
    for (yaml, ..) in YAML_ERRORS {
        seen.insert(variant(&check_workflow(yaml).unwrap_err().problem));
    }
    assert_eq!(seen, VARIANTS.iter().copied().collect());
}

#[test]
fn locating_accepts_and_refuses_the_same_texts() {
    let texts = ALL
        .into_iter()
        .flatten()
        .map(|case| case.yaml)
        .chain(YAML_ERRORS.map(|(yaml, ..)| yaml))
        .chain(FIXTURES);
    for yaml in texts {
        // Where the text with `\n` line breaks is refused: line, column and what is covered.
        let plain = yaml.replace("\r\n", "\n");
        let place = |yaml: &str, diagnostic: &Diagnostic| {
            diagnostic.span.map(|span| {
                let covered = covered(yaml, diagnostic).replace("\r\n", "\n");
                let (start, end) = (span.start, span.end);
                (start.line, start.column, end.line, end.column, covered)
            })
        };
        let at = check_workflow(&plain)
            .err()
            .map(|diagnostic| place(&plain, &diagnostic));
        // As written, with `\n` and with Windows line endings, and with a byte order mark.
        for yaml in [
            yaml.to_owned(),
            plain.clone(),
            plain.replace('\n', "\r\n"),
            format!("\u{feff}{yaml}"),
        ] {
            let found = check_workflow(&yaml)
                .err()
                .map(|diagnostic| place(&yaml, &diagnostic));
            assert_eq!(found, at, "{yaml:?}");
            match (parse_workflow(&yaml), parse_workflow_located(&yaml)) {
                (Ok(plain), Ok(located)) => {
                    assert_eq!(plain, located, "{yaml}");
                    // The static checks agree too.
                    match (validate(&plain), check_workflow(&yaml)) {
                        (Ok(()), Ok(checked)) => assert_eq!(checked, plain, "{yaml}"),
                        (Err(error), Err(diagnostic)) => {
                            assert_eq!(diagnostic.problem.to_string(), error.to_string());
                        }
                        (plain, checked) => panic!("{yaml}\n{plain:?}\n{checked:?}"),
                    }
                }
                (Err(error), Err(diagnostic)) => {
                    assert_eq!(diagnostic.problem.to_string(), error.to_string(), "{yaml}");
                    assert!(
                        diagnostic.to_string().starts_with(&error.to_string()),
                        "{yaml}"
                    );
                }
                (plain, located) => panic!("{yaml}\n{plain:?}\n{located:?}"),
            }
        }
    }
}

#[test]
fn the_fixtures_are_accepted() {
    for yaml in FIXTURES {
        parse_workflow_located(yaml).unwrap();
    }
}

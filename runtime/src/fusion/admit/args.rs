//! The `run` command line, ported from `fusion_cli.parser()`: same flags, choices, bounds and
//! defaults, including argparse's unambiguous-prefix abbreviations.

use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub struct Options {
    pub prompt: Vec<String>,
    pub mode: String,
    pub provider: Option<String>,
    pub collaborate_with: Option<String>,
    pub collaborate: bool,
    pub strategy: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub policy: Option<String>,
    pub review: String,
    pub full_context: bool,
    pub peer_model: Option<String>,
    pub transport: String,
    pub allow_paid: bool,
    pub mock: Option<String>,
    pub graph: Option<String>,
    pub file: Vec<String>,
    pub context: Vec<String>,
    pub share_relevant: bool,
    pub protect: Vec<String>,
    pub verify: Vec<Vec<String>>,
    pub memory: bool,
    pub skill: Vec<String>,
    pub spec: Vec<String>,
    pub max_objective: u64,
    pub no_local_assist: bool,
    pub plan_only: bool,
    pub agent: String,
    pub repo: Vec<String>,
    pub resume: Option<String>,
    pub retry_incomplete: bool,
    pub repair: bool,
    pub task: bool,
    pub restart: bool,
    pub migrate: bool,
    pub read_only: bool,
    pub diagnostic: String,
    pub split: bool,
    pub quiet: bool,
    pub toolchain: Vec<String>,
    pub verify_in: Vec<String>,
    pub dirty: String,
    pub workspace: bool,
    pub budget: Option<String>,
    pub claude: Vec<String>,
    pub local_first: bool,
    pub max_calls: u64,
    pub max_tokens: u64,
    pub max_seconds: u64,
    pub request_seconds: u64,
    pub max_output: u64,
    pub context_bytes: u64,
    pub jobs: u64,
    /// Flags the operator actually typed, by their full names.
    pub provided: BTreeSet<String>,
}

pub const OBJECTIVE_DEFAULT: u64 = 262_144;
pub const OBJECTIVE_HARD: u64 = 1_048_576;
pub const BUDGETS: [(&str, u64); 4] = [
    ("eco", 30_000),
    ("auto", 100_000),
    ("turbo", 200_000),
    ("deep", 300_000),
];
pub const CLAUDE_ROLES: [&str; 6] = [
    "architecture",
    "investigation",
    "implementation",
    "debugging",
    "security-review",
    "code-review",
];

pub fn budget(profile: &str) -> Option<u64> {
    BUDGETS.iter().find(|b| b.0 == profile).map(|b| b.1)
}

impl Default for Options {
    fn default() -> Self {
        Self {
            prompt: Vec::new(),
            mode: "auto".into(),
            provider: None,
            collaborate_with: None,
            collaborate: false,
            strategy: None,
            model: None,
            effort: None,
            policy: None,
            review: "auto".into(),
            full_context: false,
            peer_model: None,
            transport: "app-server".into(),
            allow_paid: false,
            mock: None,
            graph: None,
            file: Vec::new(),
            context: Vec::new(),
            share_relevant: false,
            protect: Vec::new(),
            verify: Vec::new(),
            memory: false,
            skill: Vec::new(),
            spec: Vec::new(),
            max_objective: OBJECTIVE_DEFAULT,
            no_local_assist: false,
            plan_only: false,
            agent: "auto".into(),
            repo: Vec::new(),
            resume: None,
            retry_incomplete: false,
            repair: false,
            task: false,
            restart: false,
            migrate: false,
            read_only: false,
            diagnostic: "auto".into(),
            split: false,
            quiet: false,
            toolchain: Vec::new(),
            verify_in: Vec::new(),
            dirty: "ask".into(),
            workspace: false,
            budget: None,
            claude: Vec::new(),
            local_first: false,
            max_calls: 6,
            max_tokens: 40_000,
            max_seconds: 450,
            request_seconds: 120,
            max_output: 2000,
            context_bytes: 48_000,
            jobs: 2,
            provided: BTreeSet::new(),
        }
    }
}

const SWITCHES: [&str; 17] = [
    "--collaborate",
    "--full-context",
    "--allow-paid",
    "--share-relevant",
    "--memory",
    "--no-local-assist",
    "--plan-only",
    "--retry-incomplete",
    "--repair",
    "--task",
    "--restart",
    "--migrate",
    "--read-only",
    "--split",
    "--quiet",
    "--workspace",
    "--unrestricted",
];
const BOUNDS: [(&str, u64, u64); 7] = [
    ("--max-calls", 1, 16),
    ("--max-tokens", 256, 4_000_000),
    ("--max-seconds", 1, 7200),
    ("--request-seconds", 1, 1800),
    ("--max-output", 64, 16_000),
    ("--context-bytes", 1024, 1_000_000),
    ("--jobs", 1, 3),
];
const VALUED: [&str; 30] = [
    "--mode",
    "--provider",
    "--collaborate-with",
    "--strategy",
    "--model",
    "--effort",
    "--policy",
    "--review",
    "--peer-model",
    "--transport",
    "--mock",
    "--graph",
    "--file",
    "--context",
    "--protect",
    "--verify",
    "--skill",
    "--spec",
    "--objective-file",
    "--max-objective",
    "--agent",
    "--repo",
    "--resume",
    "--diagnostic",
    "--toolchain",
    "--verify-in",
    "--dirty",
    "--budget",
    "--claude",
    "--local-first",
];

/// POSIX `shlex.split`: how a `--verify` string becomes an argv without a shell.
pub fn split(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("No closing quotation".into()),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\')) => word.push(c),
                            Some(c) => {
                                word.push('\\');
                                word.push(c);
                            }
                            None => return Err("No closing quotation".into()),
                        },
                        Some(c) => word.push(c),
                        None => return Err("No closing quotation".into()),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next().ok_or("No escaped character")?);
            }
            c => {
                started = true;
                word.push(c);
            }
        }
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

fn flag_name(typed: &str) -> Result<&'static str, String> {
    let all = || {
        SWITCHES
            .iter()
            .chain(VALUED.iter())
            .filter(|f| **f != "--local-first")
            .chain(BOUNDS.iter().map(|b| &b.0))
            .chain(std::iter::once(&"--local-first"))
            .copied()
    };
    if let Some(exact) = all().find(|f| *f == typed) {
        return Ok(exact);
    }
    let matches: Vec<&str> = all().filter(|f| f.starts_with(typed)).collect();
    match matches[..] {
        [only] => Ok(only),
        [] => Err(format!("unrecognized arguments: {typed}")),
        _ => Err(format!(
            "ambiguous option: {typed} could match {}",
            matches.join(", ")
        )),
    }
}

fn choice(flag: &str, value: &str, allowed: &[&str]) -> Result<String, String> {
    if allowed.contains(&value) {
        return Ok(value.to_owned());
    }
    Err(format!(
        "argument {flag}: invalid choice: '{value}' (choose from '{}')",
        allowed.join("', '")
    ))
}

const PROVIDERS: [&str; 4] = ["openai", "anthropic", "local", "mock"];
const MODES: [&str; 5] = ["eco", "auto", "turbo", "deep", "manual"];

/// Parses the arguments that follow `run`.
pub fn parse(argv: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut rest = argv.iter().peekable();
    // argparse takes the first contiguous run of positionals as the prompt.
    let (mut prompted, mut prompting, mut literal) = (false, false, false);
    while let Some(argument) = rest.next() {
        if !literal && argument == "--" {
            literal = true;
            continue;
        }
        if literal
            || !argument.starts_with('-')
            || argument == "-"
            || argument.contains(' ') && !argument.starts_with("--")
        {
            if prompted && !prompting {
                return Err(format!("unrecognized arguments: {argument}"));
            }
            (prompted, prompting) = (true, true);
            o.prompt.push(argument.clone());
            continue;
        }
        prompting = false;
        let (typed, attached) = match argument.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (argument.as_str(), None),
        };
        let flag = flag_name(typed)?;
        o.provided.insert(flag.to_owned());
        if SWITCHES.contains(&flag) || flag == "--local-first" {
            if attached.is_some() {
                return Err(format!("argument {flag}: ignored explicit argument"));
            }
            match flag {
                "--collaborate" => o.collaborate = true,
                "--full-context" => o.full_context = true,
                "--allow-paid" => o.allow_paid = true,
                "--share-relevant" => o.share_relevant = true,
                "--memory" => o.memory = true,
                "--no-local-assist" => o.no_local_assist = true,
                "--plan-only" => o.plan_only = true,
                "--retry-incomplete" => o.retry_incomplete = true,
                "--repair" => o.repair = true,
                "--task" => o.task = true,
                "--restart" => o.restart = true,
                "--migrate" => o.migrate = true,
                "--read-only" => o.read_only = true,
                "--split" => o.split = true,
                "--quiet" => o.quiet = true,
                "--workspace" => o.workspace = true,
                "--unrestricted" => o.budget = Some("unrestricted".into()),
                _ => o.local_first = true,
            }
            continue;
        }
        let value = match attached {
            Some(value) => value,
            None => rest
                .next_if(|v| !v.starts_with('-') || v.contains(' ') || v.len() == 1)
                .cloned()
                .ok_or_else(|| format!("argument {flag}: expected one argument"))?,
        };
        if let Some((_, low, high)) = BOUNDS.iter().find(|b| b.0 == flag) {
            let number = value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|n| (*low..=*high).contains(n))
                .ok_or_else(|| format!("argument {flag}: expected {low} to {high}"))?;
            match flag {
                "--max-calls" => o.max_calls = number,
                "--max-tokens" => o.max_tokens = number,
                "--max-seconds" => o.max_seconds = number,
                "--request-seconds" => o.request_seconds = number,
                "--max-output" => o.max_output = number,
                "--context-bytes" => o.context_bytes = number,
                _ => o.jobs = number,
            }
            continue;
        }
        match flag {
            "--mode" => o.mode = choice(flag, &value, &MODES)?,
            "--provider" => o.provider = Some(choice(flag, &value, &PROVIDERS)?),
            "--collaborate-with" => o.collaborate_with = Some(choice(flag, &value, &PROVIDERS)?),
            "--strategy" => {
                o.strategy = Some(choice(
                    flag,
                    &value,
                    &["single", "delegated", "parallel", "consensus"],
                )?);
            }
            "--model" => o.model = Some(value),
            "--effort" => {
                let efforts = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
                o.effort = Some(choice(flag, &value, &efforts)?);
            }
            "--policy" => o.policy = Some(value),
            "--review" => {
                o.review = choice(
                    flag,
                    &value,
                    &[
                        "auto",
                        "off",
                        "same",
                        "openai",
                        "anthropic",
                        "local",
                        "mock",
                    ],
                )?;
            }
            "--peer-model" => o.peer_model = Some(value),
            "--transport" => o.transport = choice(flag, &value, &["app-server", "exec"])?,
            "--mock" => o.mock = Some(value),
            "--graph" => o.graph = Some(value),
            "--file" => o.file.push(value),
            "--context" => o.context.push(value),
            "--protect" => o.protect.push(value),
            "--verify" => o.verify.push(
                split(&value)
                    .map_err(|_| format!("argument --verify: invalid split value: '{value}'"))?,
            ),
            "--skill" => o.skill.push(value),
            "--spec" | "--objective-file" => o.spec.push(value),
            "--max-objective" => {
                o.max_objective = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument {flag}: invalid int value: '{value}'"))?;
            }
            "--agent" => o.agent = choice(flag, &value, &["auto", "on", "off"])?,
            "--repo" => o.repo.push(value),
            "--resume" => o.resume = Some(value),
            "--diagnostic" => o.diagnostic = choice(flag, &value, &["auto", "on", "off"])?,
            "--toolchain" => o.toolchain.push(value),
            "--verify-in" => o.verify_in.push(value),
            "--dirty" => o.dirty = choice(flag, &value, &["ask", "committed", "snapshot"])?,
            "--budget" => {
                o.budget = Some(choice(
                    flag,
                    &value,
                    &["eco", "auto", "turbo", "deep", "research", "unrestricted"],
                )?);
            }
            "--claude" => o.claude.push(choice(flag, &value, &CLAUDE_ROLES)?),
            _ => return Err(format!("unrecognized arguments: {flag}")),
        }
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(words: &[&str]) -> Result<Options, String> {
        parse(&words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn flags_values_bounds_and_abbreviations_follow_the_python_parser() {
        let o = parsed(&[
            "--mode=eco",
            "--verify",
            "python3 -c 'print(1 )'",
            "fix",
            "the bug",
            "--max-tok",
            "500",
        ])
        .unwrap();
        assert_eq!(o.mode, "eco");
        assert_eq!(o.verify, [["python3", "-c", "print(1 )"]]);
        assert_eq!(o.prompt, ["fix", "the bug"]);
        assert!(o.provided.contains("--max-tokens"));
        assert!(parsed(&["a", "--quiet", "b"]).is_err());
        assert!(parsed(&["--jobs", "4"]).is_err());
        assert!(
            parsed(&["--max", "4"])
                .unwrap_err()
                .starts_with("ambiguous")
        );
        assert!(parsed(&["--model"]).is_err());
        assert_eq!(
            split(r#"a "b\"c" d\ e ''"#).unwrap(),
            ["a", "b\"c", "d e", ""]
        );
    }
}

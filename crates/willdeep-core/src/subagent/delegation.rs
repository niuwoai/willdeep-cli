//! Per-request permission to use an external worker. Only the host should call
//! `parse`, with the current user's original message, before adding any context.
//! Never parse a model's tool arguments, a worker brief or previous messages.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationMode {
    Off,
    /// Require the user to name this executor in the current request.
    #[default]
    Ask,
    Auto,
}

const CODEX: u8 = 1;
const AGY: u8 = 2;
const CLAUDE: u8 = 4;
const ALL: u8 = CODEX | AGY | CLAUDE;

fn executor_bit(name: &str) -> u8 {
    match name {
        "codex" => CODEX,
        "agy" | "antigravity" => AGY,
        "claude" | "claude_code" | "claude-code" => CLAUDE,
        _ => 0,
    }
}

fn named_executors(text: &str) -> u8 {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .fold(0, |bits, name| bits | executor_bit(name))
}

fn mentioned_executors(text: &str) -> u8 {
    static MENTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)@(?:external:)?(claude_code|claude-code|claude|codex|agy|antigravity)(?:[^A-Za-z0-9_-]|$)")
            .unwrap()
    });
    MENTION.captures_iter(text).fold(0, |bits, capture| {
        bits | executor_bit(&capture[1].to_ascii_lowercase())
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DelegationIntent {
    granted: u8,
    denied: u8,
    explicit: u8,
}

impl DelegationIntent {
    pub(super) fn steer(&mut self, update: Self) {
        self.denied |= update.denied;
        self.granted |= update.granted;
        self.explicit |= update.explicit;
        self.explicit &= !self.denied;
    }

    pub(crate) fn explicit_executors(&self) -> Vec<&'static str> {
        [(CODEX, "codex"), (AGY, "agy"), (CLAUDE, "claude")]
            .into_iter()
            .filter_map(|(bit, name)| (self.explicit & bit != 0).then_some(name))
            .collect()
    }

    pub fn allows(&self, executor: &str, mode: DelegationMode) -> bool {
        let bit = executor_bit(&executor.trim().to_ascii_lowercase());
        bit != 0
            && self.denied & bit == 0
            && match mode {
                DelegationMode::Off => false,
                DelegationMode::Ask => self.granted & bit != 0,
                DelegationMode::Auto => true,
            }
    }

    /// A first-line `/delegate claude,codex,agy`, `/delegate claude`, `/delegate codex`,
    /// `/delegate agy` or `/delegate none` supplies an exact allow-list. Unknown lists fail
    /// closed. Plain-language grants must start the instruction; vetoes can
    /// narrow a grant or the user's Auto setting anywhere in the request.
    pub fn parse(input: &str) -> Self {
        static LIST_COMMA: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"[,，][ \t]*(claude_code|claude-code|claude|codex|agy|antigravity)")
                .unwrap()
        });
        let input = input
            .trim()
            .to_ascii_lowercase()
            .replace("anti gravity", "antigravity")
            .replace("claude code", "claude_code");
        let first = input.lines().next().unwrap_or_default();
        // Keep "don't use Codex, agy" together without joining clauses like
        // "don't use Codex, use agy". Slash directives use the exact input.
        let prose = LIST_COMMA.replace_all(&input, "、$1");
        let mut intent = Self::default();
        if let Some(list) = first.strip_prefix("/delegate") {
            let bits = list
                .trim()
                .split(',')
                .try_fold(0, |mask, name| {
                    let bit = executor_bit(name.trim());
                    (bit != 0).then_some(mask | bit)
                })
                .filter(|_| list.starts_with(char::is_whitespace))
                .unwrap_or(0);
            intent.granted = bits;
            intent.denied = ALL & !bits;
        } else {
            let first_prose = prose.lines().next().unwrap_or_default();
            let line_clauses: Vec<&str> = clauses(first_prose).collect();
            let question_like = QUESTION_MARK.is_match(first);
            let has_task_request = line_clauses
                .iter()
                .any(|clause| TASK_REQUEST.is_match(clause));
            if !HARD_AMBIGUOUS.is_match(first) && (!question_like || has_task_request) {
                for clause in &line_clauses {
                    if veto(clause) != 0 {
                        continue;
                    }
                    let Some(captures) = GRANT.captures(clause) else {
                        break;
                    };
                    intent.granted |= named_executors(&captures["names"]);
                }
            }
            // An explicit executor mention is a request-local delegation signal, but only
            // after the full clause veto pass below. Quoted/examples/conditionals remain
            // ambiguous, and a negation always wins over this grant. Inspect only the
            // clause that contains the mention so a later question such as "是否包含"
            // inside the requested work does not suppress an explicit @ target.
            let mention_is_ambiguous = line_clauses.iter().any(|clause| {
                mentioned_executors(clause) != 0
                    && HARD_AMBIGUOUS.is_match(clause)
                    && !TASK_REQUEST.is_match(clause)
            });
            if (!question_like || has_task_request) && !mention_is_ambiguous {
                let mentioned = mentioned_executors(first);
                intent.granted |= mentioned;
                intent.explicit |= mentioned;
            }
        }
        for clause in clauses(&prose) {
            intent.denied |= veto(clause);
            // Later clauses may still narrow Auto, even if their position
            // disqualifies them from granting access under Ask.
            if (clause.contains(['只', '仅']) || clause.contains("only"))
                && let Some(captures) = GRANT.captures(clause)
            {
                let action = &captures["action"];
                if action.contains(['只', '仅']) || action.contains("only") {
                    intent.denied |= ALL & !named_executors(&captures["names"]);
                }
            }
        }
        intent.explicit &= !intent.denied;
        intent
    }
}

fn clauses(input: &str) -> impl Iterator<Item = &str> {
    static BREAK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[，,。;；!！?？\n]|\.(?:\s+|$)").unwrap());
    BREAK
        .split(input)
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
}

// Deliberately narrow. Examples, quoted excerpts and conditionals must never
// turn an Ask setting into unattended execution.
static HARD_AMBIGUOUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"["“”‘「『>`]|(?:^|\s)'|如果|假如|假设|是否|例如|示例|举例|例子|示范|演示|意思|语法|如何|怎么|只是|仅仅|讨论对象|提到|\b(if|unless|whether|example|hypothetical|quote|just discussing|mention)\b"#,
    )
    .unwrap()
});

// Pure capability questions ("可以使用 Codex 吗？") do not grant execution,
// whereas polite task requests ("哥们你现在能调用 agy, 帮我统计一下...") do.
static QUESTION_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[？?吗么]").unwrap());

static TASK_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"帮我|帮忙|请帮|给我|统计|审查|检查|修复|实现|分析|看看|查一下|跑一下|\b(?:help\s+me|review|check|test|implement|fix|analyze|summarize|inspect)\b",
    )
    .unwrap()
});

static GRANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^
        (?P<action>
            (?:(?:但|但是|而且)\s*)?
            (?:(?:哥们|兄弟|麻烦|你好|嗨|嘿)\s*)?
            (?:这次|本次|本轮|现在)?\s*
            (?:请|你(?:现在)?(?:能|可以|能不能|可不可以|帮我)?|帮我|帮忙|能不能|可不可以|可以)?\s*
            (?:(?:只|仅)(?:能|可以|可)?)?\s*
            (?:
                (?:允许|授权|同意|仅限)
                | (?:允许|授权|同意)?\s*(?:(?:把|将)(?:这项|这个)?(?:任务|工作|测试|审查))?
                  (?:使用|用|调用|派给|交给|委派给|分派给|分配给|让)
            )
            | (?:please\s+)?(?:(?:can|could)\s+you\s+|you\s+(?:can|may)\s+)?(?:only\s+)?
              (?:use|allow|authorize|let|delegate(?:\s+(?:this|the\s+task))?\s+to|assign\s+to)
              \s+(?:only\s+)?
        )\s*
        (?P<names>
            (?:claude_code|claude-code|claude|codex|agy|antigravity)
            (?:\s*(?:或是|或者|或|和|与|及|、|/|&|\s+and\s+|\s+or\s+)\s*(?:claude_code|claude-code|claude|codex|agy|antigravity))*
        )
        (?:$|\s*(?:吧|做|来|帮|去|执行|处理|检查|审查|审核|测试|实现|修改|编写|修复|负责|作为|完成|参与|统计|分析|看看)
             |\s+(?:to|for|as|review|check|test|implement|fix|do|run)\b)",
    )
    .unwrap()
});

fn veto(clause: &str) -> u8 {
    static NEGATIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"禁止|拒绝|禁用|不允许|不得|不许|不要|不能|不可|无需|不用|别|勿|不准|不授权|不派|不委派|不调用|不使用|\b(no|not|never|without|avoid|deny|disabled?|forbid|forbidden|don['’]t|do\s+not)\b",
        )
        .unwrap()
    });
    static DELEGATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"外部|外置|子\s*(?:代理|智能体|模型|agent)|委派|分派|派工|派给|派发|\b(external|sub[ -]?agents?|delegat(?:e|ing|ion))\b",
        )
        .unwrap()
    });
    if !NEGATIVE.is_match(clause) {
        return 0;
    }
    let bits = named_executors(clause);
    if bits == 0 && DELEGATION.is_match(clause) {
        ALL
    } else {
        bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(input: &str, mode: DelegationMode) -> u8 {
        let policy = DelegationIntent::parse(input);
        u8::from(policy.allows("codex", mode))
            | (u8::from(policy.allows("agy", mode)) << 1)
            | (u8::from(policy.allows("claude", mode)) << 2)
    }

    #[test]
    fn settings_are_a_ceiling_and_permissions_are_request_local() {
        assert_eq!(DelegationMode::default(), DelegationMode::Ask);
        assert_eq!(allowed("用 Codex", DelegationMode::Off), 0);
        assert_eq!(allowed("用 Codex", DelegationMode::Ask), CODEX);
        assert_eq!(allowed("用 Claude Code", DelegationMode::Ask), CLAUDE);
        assert_eq!(allowed("继续", DelegationMode::Ask), 0);
        assert_eq!(allowed("继续", DelegationMode::Auto), ALL);
        assert!(!DelegationIntent::default().allows("unknown", DelegationMode::Auto));
    }

    #[test]
    fn exact_list_limits_auto_and_never_overrides_a_veto() {
        for mode in [DelegationMode::Ask, DelegationMode::Auto] {
            for (text, expected) in [
                ("/delegate none\n用 agy", 0),
                ("/delegate codex, agy\n请做审查", CODEX | AGY),
                ("/delegate claude, codex, agy\n请做审查", ALL),
                ("/delegate claude\n用 codex 测试", CLAUDE),
                ("/delegate agy\n用 codex 测试", AGY),
                ("/delegate codex,agy\n不要用 Codex", AGY),
                ("/delegate codex,unknown", 0),
                ("/delegatecodex", 0),
                ("这次只允许 Codex", CODEX),
                ("这次只允许 Claude Code", CLAUDE),
                ("Use only Antigravity for review", AGY),
                ("只允许用 agy 和 codex，禁止用 agy", CODEX),
                ("只允许把任务派给 codex", CODEX),
                ("这次只能用 agy", AGY),
            ] {
                assert_eq!(allowed(text, mode), expected, "{text}");
            }
        }
    }

    #[test]
    fn grants_need_a_direct_instruction_and_a_named_executor() {
        for (text, expected) in [
            ("用 agy 做审查", AGY),
            ("用 claude code 帮我审查代码", CLAUDE),
            ("请把任务派给 Codex", CODEX),
            ("允许派给codex或是agy", CODEX | AGY),
            ("允许派给 claude、codex 和 agy", ALL),
            ("Please delegate this to Codex and AGY", CODEX | AGY),
            ("Please use Claude Code to review", CLAUDE),
            ("You may use Anti Gravity to review", AGY),
            (
                "哥们你现在能调用 agy,帮我统计一下最近一周的 git 提交吗、看看都是啥需求",
                AGY,
            ),
            ("Can you use claude code to review this?", CLAUDE),
            ("可以使用 Codex 吗？", 0),
            ("例如，用 agy 做审查", 0),
            ("用 Codex 做例子", 0),
            ("Use Codex if my token budget permits", 0),
            ("Add support for Codex or agy workers", 0),
            ("解释下面这段话\n用 agy 做审查", 0),
            ("用户可以允许，也可以禁止派给codex或是agy等", 0),
            ("“用 codex 做审查”", 0),
            ("> 禁止使用 Codex, 用 agy 做审查", 0),
            ("> use codex", 0),
            ("```text\n/delegate agy\n```", 0),
            ("Use codex-helper", 0),
            ("Use codex.md for setup", 0),
            ("用 agy2", 0),
        ] {
            assert_eq!(allowed(text, DelegationMode::Ask), expected, "{text}");
        }
    }

    #[test]
    fn explicit_at_mentions_grant_only_the_mentioned_executor() {
        for (text, expected) in [
            ("@agy 检查日志", AGY),
            ("@external:claude 实现功能", CLAUDE),
            ("@codex @agy 对比方案", CODEX | AGY),
            ("@agy 检查 README 是否包含路由说明", AGY),
            ("@ChatGPT 检查日志", 0),
            ("@claude 只是讨论对象", 0),
            ("如果需要再派给 Claude", 0),
        ] {
            assert_eq!(allowed(text, DelegationMode::Ask), expected, "{text}");
        }
    }

    #[test]
    fn explicit_at_targets_are_exposed_only_for_hard_routing() {
        assert_eq!(
            DelegationIntent::parse("@agy 检查日志").explicit_executors(),
            vec!["agy"]
        );
        assert_eq!(
            DelegationIntent::parse("@codex @claude 对比方案").explicit_executors(),
            vec!["codex", "claude"]
        );
        assert!(
            DelegationIntent::parse("@claude 只是讨论对象")
                .explicit_executors()
                .is_empty()
        );
        assert!(
            DelegationIntent::parse("@agy 但不要派给 agy")
                .explicit_executors()
                .is_empty()
        );
    }

    #[test]
    fn negation_overrides_explicit_at_mentions() {
        for (text, expected) in [
            ("@agy 但不要派给 agy", 0),
            ("@claude 不要派给 Claude，但允许 Codex", CODEX),
            ("@agy 不要让任何外部 Agent 接手", 0),
        ] {
            assert_eq!(allowed(text, DelegationMode::Ask), expected, "{text}");
        }
    }

    #[test]
    fn vetoes_apply_even_when_automatic_dispatch_is_enabled() {
        for (text, expected) in [
            ("禁止派给codex或是agy", CLAUDE),
            ("禁止派给claude、codex或是agy", 0),
            ("不要用外部子agent", 0),
            ("先修复。不要让 Codex 接手", AGY | CLAUDE),
            ("不许调用 antigravity", CODEX | CLAUDE),
            ("不要调用 claude code", CODEX | AGY),
            ("Don't delegate this to agy", CODEX | CLAUDE),
            ("Do not use Codex or AGY", CLAUDE),
            ("Do not use Codex, agy", CLAUDE),
            ("No external agents", 0),
            ("Never delegate", 0),
            ("请勿派给 Codex，允许用 agy", AGY | CLAUDE),
            ("帮我修复。只允许 Codex", CODEX),
            ("/delegate codex,agy\nOnly use Codex.", CODEX),
            ("用 Codex 审查，不要派给 Codex", AGY | CLAUDE),
        ] {
            assert_eq!(allowed(text, DelegationMode::Auto), expected, "{text}");
        }
    }
}

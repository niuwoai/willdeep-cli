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
const BOTH: u8 = CODEX | AGY;

fn executor_bit(name: &str) -> u8 {
    match name {
        "codex" => CODEX,
        "agy" | "antigravity" => AGY,
        _ => 0,
    }
}

fn named_executors(text: &str) -> u8 {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .fold(0, |bits, name| bits | executor_bit(name))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DelegationIntent {
    granted: u8,
    denied: u8,
}

impl DelegationIntent {
    pub(super) fn steer(&mut self, update: Self) {
        self.denied |= update.denied;
        self.granted |= update.granted;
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

    /// A first-line `/delegate codex,agy`, `/delegate codex`, `/delegate agy`
    /// or `/delegate none` supplies an exact allow-list. Unknown lists fail
    /// closed. Plain-language grants must start the instruction; vetoes can
    /// narrow a grant or the user's Auto setting anywhere in the request.
    pub fn parse(input: &str) -> Self {
        static LIST_COMMA: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[,，][ \t]*(codex|agy|antigravity)").unwrap());
        let input = input
            .trim()
            .to_ascii_lowercase()
            .replace("anti gravity", "antigravity");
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
            intent.denied = BOTH & !bits;
        } else if !AMBIGUOUS.is_match(first) {
            for clause in clauses(prose.lines().next().unwrap_or_default()) {
                if veto(clause) != 0 {
                    continue;
                }
                let Some(captures) = GRANT.captures(clause) else {
                    break;
                };
                intent.granted |= named_executors(&captures["names"]);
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
                    intent.denied |= BOTH & !named_executors(&captures["names"]);
                }
            }
        }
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

// Deliberately narrow. Mere mentions, examples, questions, quoted excerpts
// and conditionals must not turn an Ask setting into unattended execution.
static AMBIGUOUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"[？?吗么"“”‘「『>`]|(?:^|\s)'|如果|假如|假设|是否|例如|示例|举例|例子|示范|演示|意思|语法|如何|怎么|\b(if|unless|whether|example|hypothetical|quote)\b"#,
    )
    .unwrap()
});

static GRANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)^
        (?P<action>
            (?:这次|本次|本轮)?\s*(?:请|你可以|可以)?\s*(?:(?:只|仅)(?:能|可以|可)?)?\s*
            (?:
                (?:允许|授权|同意|仅限)
                | (?:允许|授权|同意)?\s*(?:(?:把|将)(?:这项|这个)?(?:任务|工作|测试|审查))?
                  (?:使用|用|调用|派给|交给|委派给|分派给|分配给|让)
            )
            | (?:please\s+)?(?:you\s+(?:can|may)\s+)?(?:only\s+)?
              (?:use|allow|authorize|let|delegate(?:\s+(?:this|the\s+task))?\s+to|assign\s+to)
              \s+(?:only\s+)?
        )\s*
        (?P<names>
            (?:codex|agy|antigravity)
            (?:\s*(?:或是|或者|或|和|与|及|、|/|&|\s+and\s+|\s+or\s+)\s*(?:codex|agy|antigravity))*
        )
        (?:$|\s*(?:吧|做|来|帮|去|执行|处理|检查|审查|审核|测试|实现|修改|编写|修复|负责|作为|完成|参与)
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
        BOTH
    } else {
        bits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(input: &str, mode: DelegationMode) -> u8 {
        let policy = DelegationIntent::parse(input);
        u8::from(policy.allows("codex", mode)) | (u8::from(policy.allows("agy", mode)) << 1)
    }

    #[test]
    fn settings_are_a_ceiling_and_permissions_are_request_local() {
        assert_eq!(DelegationMode::default(), DelegationMode::Ask);
        assert_eq!(allowed("用 Codex", DelegationMode::Off), 0);
        assert_eq!(allowed("用 Codex", DelegationMode::Ask), CODEX);
        assert_eq!(allowed("继续", DelegationMode::Ask), 0);
        assert_eq!(allowed("继续", DelegationMode::Auto), BOTH);
        assert!(!DelegationIntent::default().allows("unknown", DelegationMode::Auto));
    }

    #[test]
    fn exact_list_limits_auto_and_never_overrides_a_veto() {
        for mode in [DelegationMode::Ask, DelegationMode::Auto] {
            for (text, expected) in [
                ("/delegate none\n用 agy", 0),
                ("/delegate codex, agy\n请做审查", BOTH),
                ("/delegate agy\n用 codex 测试", AGY),
                ("/delegate codex,agy\n不要用 Codex", AGY),
                ("/delegate codex,unknown", 0),
                ("/delegatecodex", 0),
                ("这次只允许 Codex", CODEX),
                ("Use only Antigravity for review", AGY),
                ("允许用 agy 和 codex，禁止用 agy", CODEX),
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
            ("请把任务派给 Codex", CODEX),
            ("允许派给codex或是agy", BOTH),
            ("Please delegate this to Codex and AGY", BOTH),
            ("You may use Anti Gravity to review", AGY),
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
    fn vetoes_apply_even_when_automatic_dispatch_is_enabled() {
        for (text, expected) in [
            ("禁止派给codex或是agy", 0),
            ("不要用外部子agent", 0),
            ("先修复。不要让 Codex 接手", AGY),
            ("不许调用 antigravity", CODEX),
            ("Don't delegate this to agy", CODEX),
            ("Do not use Codex or AGY", 0),
            ("Do not use Codex, agy", 0),
            ("No external agents", 0),
            ("Never delegate", 0),
            ("请勿派给 Codex，允许用 agy", AGY),
            ("帮我修复。只允许 Codex", CODEX),
            ("/delegate codex,agy\nOnly use Codex.", CODEX),
            ("用 Codex 审查，不要派给 Codex", AGY),
        ] {
            assert_eq!(allowed(text, DelegationMode::Auto), expected, "{text}");
        }
    }
}

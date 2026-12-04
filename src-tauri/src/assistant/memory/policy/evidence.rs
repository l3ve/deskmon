use super::{contains_any, folded, Rejection, MAX_EVIDENCE};

const SENTENCE_ENDS: &[char] = &['。', '！', '？', '!', '?', '；', ';', '\n'];
const CLAUSE_ENDS: &[char] = &['，', ',', '：', ':'];
const NON_DURABLE: &[&str] = &[
    "这次",
    "这一次",
    "这回",
    "本次",
    "这轮",
    "这一轮",
    "这份",
    "这个任务",
    "今天先",
    "仅供参考",
    "例子",
    "暂定",
    "暂时",
    "仅本轮",
    "只用于本轮",
    "举个例",
    "例如",
    "比如",
    "假设",
    "假如",
    "之前说过",
    "之前我说过",
    "我说过",
    "他说",
    "他以前说过",
    "她说",
    "有人说",
    "转述",
    "引用",
    "助手：",
    "助手:",
    "用户：",
    "用户:",
    "for example",
    "suppose ",
    "hypothetically",
    "this time",
    "for now",
    "for this task",
    "for this one",
    "someone said",
    "previously said",
];
const LONG_TERM: &[&str] = &[
    "以后",
    "今后",
    "往后",
    "从此",
    "从现在起",
    "从今天起",
    "默认",
    "长期",
    "一律",
    "始终",
    "向来",
    "习惯",
    "一贯",
    "每次",
    "一直",
    "通常",
    "平时",
    "偏好",
    "我喜欢",
    "我更喜欢",
    "我更倾向",
    "记住",
    "统一用",
    "规定",
    "约定",
    "from now on",
    "going forward",
    "in future",
    "in the future",
    "by default",
    "always",
    "usually",
    "normally",
    "prefer",
    "i like ",
    "i tend to ",
    "remember that",
    "every time",
    "as a rule",
];
const BACKGROUND: &[&str] = &[
    "我常住",
    "我住在",
    "我居住",
    "我的常住地",
    "我叫",
    "我姓",
    "我来自",
    "我出生",
    "我的家乡",
    "我的母语",
    "我从事",
    "我的职业",
    "我是一名",
    "i live in ",
    "i am based in ",
    "i'm based in ",
    "i grew up in ",
    "my name is ",
    "my native language",
    "i work as ",
];
const ADOPTION: &[&str] = &[
    "已采用",
    "已经采用",
    "已启用",
    "已经启用",
    "已迁移到",
    "已经迁移到",
    "正式采用",
    "正式使用",
    "现在用的是",
    "现在使用",
    "项目使用",
    "项目采用",
    "仓库使用",
    "仓库采用",
    "技术栈是",
    "栈是",
    "has adopted ",
    "we use ",
    "we adopted ",
    "uses ",
    "has migrated to ",
    "standardized on ",
    "our stack is ",
];

pub(super) struct Excerpt<'a> {
    pub(super) offset: usize,
    pub(super) statement: &'a str,
    quote: &'a str,
    quote_start: usize,
}

impl Excerpt<'_> {
    pub(super) fn permits_automatic_replacement(&self, text: &str) -> bool {
        let lead = &self.statement[..self.quote_start];
        let trailing = &text[self.offset + self.statement.len() - self.quote_start..];
        !trailing.starts_with(['?', '？'])
            && !self.quote.contains(['?', '？'])
            && !within_quote(&text[..self.offset])
            && eligible_prefix(lead)
            && eligible_prefix(self.quote)
            && !tentative(lead)
            && !tentative(self.quote)
            && explicit_replacement(self.statement, self.quote)
    }
}

pub(super) fn find<'a>(text: &'a str, quote: &str) -> Result<Excerpt<'a>, Rejection> {
    if quote.is_empty() || quote.len() > MAX_EVIDENCE {
        return Err(Rejection::InvalidEvidenceLength);
    }
    let (offset, quote) = text
        .rmatch_indices(quote)
        .next()
        .ok_or(Rejection::EvidenceNotFound)?;
    let left = &text[..offset];
    let right = &text[offset + quote.len()..];
    let preceding = left.rsplit(SENTENCE_ENDS).next().unwrap_or_default();
    let following = right.split(SENTENCE_ENDS).next().unwrap_or_default();
    let start = offset - preceding.len();
    let end = offset + quote.len() + following.len();
    Ok(Excerpt {
        offset,
        statement: &text[start..end],
        quote,
        quote_start: preceding.len(),
    })
}

fn eligible_prefix(prefix: &str) -> bool {
    let prefix = folded(prefix);
    !prefix.starts_with(['>', '「', '『', '“', '《', '"', '`'])
        && !contains_any(&prefix, NON_DURABLE)
}

fn within_quote(left: &str) -> bool {
    let line = left.rsplit('\n').next().unwrap_or_default();
    let pairs = [
        ('「', '」'),
        ('『', '』'),
        ('“', '”'),
        ('《', '》'),
        ('‘', '’'),
    ];
    left.matches("```").count() % 2 == 1
        || (line.matches('`').count() % 2 == 1)
        || line.trim_start().starts_with('>')
        || line.matches('"').count() % 2 == 1
        || pairs
            .into_iter()
            .any(|(open, close)| line.matches(open).count() > line.matches(close).count())
}

fn affirmative_learning(clause: &str) -> bool {
    let clause = folded(clause);
    let long_term = contains_any(&clause, LONG_TERM);
    let direct_statement = contains_any(&clause, BACKGROUND) || contains_any(&clause, ADOPTION);
    long_term || direct_statement
}

fn tentative(clause: &str) -> bool {
    let clause = folded(clause);
    contains_any(
        &clause,
        &[
            "可能",
            "考虑",
            "或许",
            "打算",
            "想试试",
            "是否",
            "要不要",
            "不确定",
            "还没决定",
            "might ",
            "maybe",
            "considering",
            "thinking about",
            "planning to",
            "not sure",
            "should we",
        ],
    ) || clause.starts_with("if we ")
}

const SWITCH: &[&str] = &[
    "以后改用",
    "以后改为",
    "以后都改为",
    "今后改为",
    "今后改用",
    "以后统一改",
    "以后只用",
    "从现在起改",
    "instead from now on",
    "switch to",
    "use instead",
];
const REVOKE: &[&str] = &[
    "作废",
    "废除旧",
    "撤销原",
    "撤销旧",
    "取代旧",
    "替换原",
    "替换之前",
    "overrides my previous",
    "replace the old",
    "no longer use",
    "revoke the previous",
];

fn revocation_only(clause: &str) -> bool {
    let clause = folded(clause);
    contains_any(&clause, REVOKE) && !contains_any(&clause, SWITCH)
}

pub(super) fn explicit_replacement(statement: &str, assertion: &str) -> bool {
    let assertion = folded(assertion);
    if contains_any(
        &assertion,
        &[
            "以后也可以",
            "也能用",
            "也可以改用",
            "can also",
            "could also",
        ],
    ) {
        return false;
    }
    let negated = |clause: &str| {
        contains_any(
            clause,
            &[
                "不作废",
                "别作废",
                "不要",
                "不能",
                "不会",
                "不用",
                "不必",
                "没有",
                "无需",
                "不应",
                "不改",
                "无须",
                "未作废",
                "保留",
                "don't",
                "do not",
                "should not",
                "never",
                "not replace",
                "won't",
                "will not",
                "keep the old",
                "keep the previous",
                "might",
                "maybe",
            ],
        )
    };
    if contains_any(&assertion, SWITCH) && !negated(&assertion) {
        return true;
    }

    let clauses = statement.split(CLAUSE_ENDS);
    let distinct_rules = clauses
        .clone()
        .filter(|clause| {
            affirmative_learning(clause) && !revocation_only(clause) && !tentative(clause)
        })
        .count();
    clauses.map(folded).any(|clause| {
        !negated(&clause)
            && !tentative(&clause)
            && eligible_prefix(&clause)
            && contains_any(&clause, REVOKE)
            && (!clause.contains("作废") || clause.ends_with("作废") || clause.ends_with("作废了"))
            && (clause == assertion || (distinct_rules <= 1 && revocation_only(&clause)))
    })
}

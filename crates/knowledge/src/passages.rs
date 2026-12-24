//! Splits text into short passages and compares them with a question.

/// Small enough that several fit in a small local model's context.
pub const PASSAGE: usize = 800;
/// Repeated at the start of the next passage, so a fact is not cut in half.
const OVERLAP: usize = 120;

/// Passages of about [`PASSAGE`] characters, cut at paragraph or sentence ends.
pub fn split(text: &str) -> Vec<String> {
    let chars: Vec<char> = tidy(text).chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let limit = (start + PASSAGE).min(chars.len());
        let end = if limit == chars.len() { limit } else { cut(&chars, start + PASSAGE / 2, limit) };
        let piece: String = chars[start..end].iter().collect();
        if !piece.trim().is_empty() {
            out.push(piece.trim().to_owned());
        }
        if end == chars.len() {
            break;
        }
        // Start the overlap at a word.
        let back = end - OVERLAP;
        start = (back..end).find(|&i| chars[i].is_whitespace()).map_or(end, |i| i + 1);
    }
    out
}

/// The best place to cut in `from..to`: after a paragraph, a sentence, a word.
fn cut(c: &[char], from: usize, to: usize) -> usize {
    let last = |f: &dyn Fn(usize) -> bool| (from..to).rev().find(|&i| f(i)).map(|i| i + 1);
    last(&|i| c[i] == '\n' && i > 0 && c[i - 1] == '\n')
        .or_else(|| last(&|i| c[i] == '\n' || (c[i].is_whitespace() && i > 0 && ".!?".contains(c[i - 1]))))
        .or_else(|| last(&|i| c[i].is_whitespace()))
        .unwrap_or(to)
}

/// One space between words, at most one empty line between paragraphs.
pub fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut empty = 0;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ").replace('\0', "");
        if line.is_empty() {
            empty += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if empty > 0 { "\n\n" } else { "\n" });
        }
        empty = 0;
        out.push_str(&line);
    }
    out
}

const COMMON: &[&str] = &[
    "a", "about", "all", "an", "and", "any", "are", "as", "at", "be", "by", "can", "did", "do", "does", "find", "for", "from", "get", "give", "had", "has",
    "have", "how", "i", "in", "into", "is", "it", "its", "me", "my", "of", "on", "or", "our", "please", "say", "says", "tell", "that", "the", "their",
    "them", "there", "these", "they", "this", "to", "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with", "you", "your",
];

/// The words of a question that matter for finding text, in any language.
pub fn words(question: &str) -> Vec<String> {
    let all: Vec<String> = question
        .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation() || "“”‘’–—…«»।".contains(c))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut out: Vec<String> = Vec::new();
    for w in all.iter().filter(|w| !COMMON.contains(&w.as_str())) {
        if !out.contains(w) {
            out.push(w.clone());
        }
    }
    // A question made only of common words is still a question.
    let mut out = if out.is_empty() { all } else { out };
    out.truncate(16);
    out
}

/// How many of the words a text has, tolerating endings ("prices", "price").
pub fn matches(text: &str, words: &[String]) -> usize {
    let text = text.to_lowercase();
    words.iter().filter(|w| text.contains(&stem(w))).count()
}

fn stem(w: &str) -> String {
    let n = w.chars().count();
    // Numbers and short words must match as they are.
    let keep = if n <= 4 || w.chars().any(|c| c.is_numeric()) { n } else { (n - 2).max(4) };
    w.chars().take(keep).collect()
}

/// Fewest words a passage must share with the question to count as found.
pub fn enough(words: &[String]) -> usize {
    match words.len() {
        0 | 1 => 1,
        2..=5 => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passages_cover_everything_in_order_and_stay_short() {
        let text: String = (0..400).map(|i| format!("Sentence number {i} is here. ")).collect();
        let parts = split(&text);
        assert!(parts.len() > 5 && parts.iter().all(|p| p.chars().count() <= PASSAGE));
        assert!((0..400).all(|i| parts.iter().any(|p| p.contains(&format!("number {i} is here.")))));
        // Text without a single space still ends.
        assert!(split(&"x".repeat(5000)).len() >= 6);
        assert!(split(" \n\n ").is_empty());
    }

    #[test]
    fn questions_keep_the_words_that_matter() {
        assert_eq!(words("What is the refund policy, please?"), ["refund", "policy"]);
        assert_eq!(words("who are you"), ["who", "are", "you"]);
        assert_eq!(matches("Refunds are described in our policies.", &words("refund policies 2024")), 2);
        // Sinhala words stay whole.
        assert_eq!(words("ගෙවීම් ප්‍රතිපත්තිය කුමක්ද?").len(), 3);
    }
}

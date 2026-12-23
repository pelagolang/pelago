//! Profile-guided builds. `run --profile-out=<file>` runs a program in the interpreter and writes how often
//! each function called each other one; `build --profile-use=<file>` gives that to the inliner, which then
//! copies a somewhat larger function into a caller that calls it often. A profile never changes what a
//! program does: a missing, stale or wrong one only changes which calls are inlined.

use std::collections::{HashMap, HashSet};

/// One measured call: caller, callee, times.
pub type Call = (String, String, u64);

const HEADER: &str = "pelago-profile 1";

/// A call is hot when it makes up at least this part of all calls, and happened this often.
const HOT_PART: u64 = 100;
const HOT_LEAST: u64 = 100;

/// The text of a profile file, most frequent calls first.
pub fn write(mut calls: Vec<Call>) -> String {
    calls.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| (&a.0, &a.1).cmp(&(&b.0, &b.1))));
    let mut out = format!("{HEADER}\n");
    for (caller, callee, times) in calls {
        out.push_str(&format!("{times}\t{caller}\t{callee}\n"));
    }
    out
}

/// The hot calls of a profile file, as the callees of each caller.
pub fn hot(text: &str) -> Result<HashMap<String, HashSet<String>>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(format!("not a profile: the first line is not `{HEADER}`"));
    }
    let mut calls = Vec::new();
    for (i, line) in lines.enumerate() {
        let mut parts = line.split('\t');
        match (
            parts.next().and_then(|n| n.parse::<u64>().ok()),
            parts.next(),
            parts.next(),
            parts.next(),
        ) {
            (Some(times), Some(caller), Some(callee), None) => calls.push((caller, callee, times)),
            _ => return Err(format!("not a profile: line {} is damaged", i + 2)),
        }
    }
    let total = calls.iter().fold(0u64, |t, c| t.saturating_add(c.2));
    let least = (total / HOT_PART).max(HOT_LEAST);
    let mut out: HashMap<String, HashSet<String>> = HashMap::new();
    for (caller, callee, times) in calls {
        if times >= least {
            out.entry(caller.to_string())
                .or_default()
                .insert(callee.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_keeps_the_hot_calls() {
        let text = write(vec![
            ("main".into(), "rare".into(), 3),
            ("main".into(), "busy".into(), 100_000),
        ]);
        let h = hot(&text).unwrap();
        assert!(h["main"].contains("busy"));
        assert!(!h["main"].contains("rare"));
        assert!(hot("something else\n").is_err());
        assert!(hot("pelago-profile 1\nx\ty\n").is_err());
    }
}

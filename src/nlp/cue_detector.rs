use crate::config::CuePatterns;
use anyhow::{Context, Result};
use regex::{RegexSet, RegexSetBuilder};

/// Which cue groups a sentence matched.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Cues {
    pub alert: bool,
    pub definition: bool,
    pub complexity: bool,
    pub formula: bool,
    pub action: bool,
    pub decision: bool,
}

impl Cues {
    pub fn is_callout(self) -> bool {
        self.alert || self.definition || self.complexity
    }

    /// Multiplier for the sentence's TextRank score.
    pub fn boost(self) -> f32 {
        1.0 + 0.8 * f32::from(self.alert)
            + 0.5 * f32::from(self.definition)
            + 0.5 * f32::from(self.complexity)
            + 0.3 * f32::from(self.formula)
            + 0.3 * f32::from(self.action)
            + 0.5 * f32::from(self.decision)
    }
}

pub struct CueDetector {
    alert: RegexSet,
    definition: RegexSet,
    complexity: RegexSet,
    formula: RegexSet,
    action: RegexSet,
    decision: RegexSet,
}

impl CueDetector {
    pub fn new(patterns: &CuePatterns) -> Result<Self> {
        let compile = |name: &str, list: &[String]| {
            RegexSetBuilder::new(list)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("Bad pattern in cues.{name}"))
        };
        Ok(Self {
            alert: compile("alert", &patterns.alert)?,
            definition: compile("definition", &patterns.definition)?,
            complexity: compile("complexity", &patterns.complexity)?,
            formula: compile("formula", &patterns.formula)?,
            action: compile("action", &patterns.action)?,
            decision: compile("decision", &patterns.decision)?,
        })
    }

    pub fn detect(&self, sentence: &str) -> Cues {
        Cues {
            alert: self.alert.is_match(sentence),
            definition: self.definition.is_match(sentence),
            complexity: self.complexity.is_match(sentence),
            formula: self.formula.is_match(sentence),
            action: self.action.is_match(sentence),
            decision: self.decision.is_match(sentence),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn default_patterns_flag_the_right_groups() {
        let d = CueDetector::new(&Config::parse("").unwrap().cues).unwrap();
        let groups = |s| {
            let c = d.detect(s);
            [c.alert, c.definition, c.complexity, c.formula]
        };
        assert_eq!(groups("This is a frequently asked Interview question."), [true, false, false, false]);
        assert_eq!(groups("ACID stands for atomicity and so on."), [false, true, false, false]);
        assert_eq!(groups("Lookup is O(log n) here."), [false, false, true, true]);
        assert_eq!(groups("So it runs in O of n."), [false, false, true, true]);
        assert_eq!(groups("One disadvantage is memory."), [false, false, true, false]);
        assert_eq!(groups("Force equals mass times acceleration."), [false, false, false, true]);
        assert_eq!(groups("Yah baat yaad rakhna, exam mein aata hai."), [true, false, false, false]);
        assert_eq!(groups("Inhen view buttons kahte hain."), [false, true, false, false]);
        assert_eq!(groups("Recursion ka matlab hai khud ko call karna."), [false, true, false, false]);
        assert_eq!(groups("Iska sabse bada faayda speed hai."), [false, false, true, false]);
        assert_eq!(groups("Let us move on to the next slide."), [false; 4]);
    }

    #[test]
    fn tasks_and_decisions_are_found_in_meetings() {
        let d = CueDetector::new(&Config::parse("").unwrap().cues).unwrap();
        for task in [
            "Priya, can you send the budget?",
            "I'll check it with the bank.",
            "We need to finish the design by Friday.",
            "Aap report bhej dena.",
            "Ye kal tak karna hai.",
        ] {
            assert!(d.detect(task).action, "{task}");
        }
        assert!(d.detect("Okay, we have decided to launch in June.").decision);
        assert!(d.detect("Let's go with the blue one.").decision);
        let nothing = d.detect("The weather was nice on the trip.");
        assert!(!nothing.action && !nothing.decision);
    }

    #[test]
    fn bad_pattern_names_its_group() {
        let mut p = Config::parse("").unwrap().cues;
        p.alert.push("(".into());
        let err = CueDetector::new(&p).err().unwrap();
        assert!(err.to_string().contains("cues.alert"));
    }
}

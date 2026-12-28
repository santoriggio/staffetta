//! Comparing versions of an agent: the table, and what its keys do.

use crossterm::event::{KeyCode, KeyEvent};
use staffetta_runner::{Cell, EvalPlan, Variant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Waiting for the user to accept the number of calls.
    Asking,
    Running,
    Done,
}

#[derive(Debug)]
pub struct Eval {
    pub agent: String,
    pub cases: Vec<String>,
    pub variants: Vec<Variant>,
    pub times: usize,
    pub calls: usize,
    pub can_write: bool,
    pub state: State,
    pub cells: Vec<Cell>,
    /// Position among the cases.
    pub selected: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Wish {
    Back,
    Start,
    Stop,
    /// All the runs of a case.
    Open(String),
    /// The versions to compare, where `None` is the agent as it is now.
    Differences(Option<u32>, Option<u32>),
}

impl Eval {
    pub fn new(plan: &EvalPlan) -> Self {
        Self {
            agent: plan.agent.clone(),
            cases: plan.cases.iter().map(|case| case.name.clone()).collect(),
            variants: plan.variants.iter().map(|(v, _)| v.clone()).collect(),
            times: plan.times,
            calls: plan.calls(),
            can_write: plan.can_write(),
            state: State::Asking,
            cells: Vec::new(),
            selected: 0,
        }
    }

    /// How many runs passed and how many there were, of one case or of all.
    pub fn score(&self, case: Option<&str>, variant: &Variant) -> (usize, usize) {
        let variant = variant.to_string();
        let mut score = (0, 0);
        for cell in &self.cells {
            if cell.variant == variant && case.is_none_or(|case| cell.case == case) {
                score.0 += usize::from(cell.passed());
                score.1 += 1;
            }
        }
        score
    }

    /// What the table alone does not make obvious.
    pub fn remark(&self) -> Option<String> {
        let ([first, .., last], State::Done) = (&self.variants[..], self.state) else {
            return None;
        };
        let share = |case: &str, variant| {
            let (passed, all) = self.score(Some(case), variant);
            passed * 100 / all.max(1)
        };
        let worse: Vec<_> = self
            .cases
            .iter()
            .filter(|case| share(case, last) < share(case, first))
            .map(String::as_str)
            .collect();
        Some(if worse.is_empty() {
            format!("{last} does no case worse than {first}.")
        } else {
            format!("{last} does worse than {first} on: {}.", worse.join(", "))
        })
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Wish> {
        match (key.code, self.state) {
            (KeyCode::Enter | KeyCode::Char('1' | 'y'), State::Asking) => Some(Wish::Start),
            (KeyCode::Esc | KeyCode::Char('2' | 'n'), State::Asking) => Some(Wish::Stop),
            (_, State::Asking) => None,
            (KeyCode::Esc | KeyCode::Char('q'), _) => Some(Wish::Back),
            (KeyCode::Char('x'), State::Running) => Some(Wish::Stop),
            (KeyCode::Up, _) => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            (KeyCode::Down, _) => {
                self.selected = (self.selected + 1).min(self.cases.len().saturating_sub(1));
                None
            }
            (KeyCode::Enter, _) => Some(Wish::Open(self.cases.get(self.selected)?.clone())),
            (KeyCode::Char('d'), _) => {
                let first = self.variants.first()?.version;
                let last = self.variants.last()?.version;
                Some(Wish::Differences(first, last))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use staffetta_core::adapter::Usage;

    pub fn eval() -> Eval {
        let cell = |case: &str, variant: &str, passed: bool| Cell {
            case: case.to_owned(),
            variant: variant.to_owned(),
            run: None,
            wrong: if passed {
                vec![]
            } else {
                vec!["bad".to_owned()]
            },
            seconds: 1.0,
            usage: Usage::default(),
        };
        Eval {
            agent: "explorer".to_owned(),
            cases: vec!["dates".to_owned(), "email".to_owned()],
            variants: vec!["v3".parse().unwrap(), "v4".parse().unwrap()],
            times: 1,
            calls: 4,
            can_write: false,
            state: State::Done,
            cells: vec![
                cell("dates", "v3", false),
                cell("dates", "v4", true),
                cell("email", "v3", true),
                cell("email", "v4", false),
            ],
            selected: 0,
        }
    }

    #[test]
    fn a_case_that_got_worse_is_pointed_out() {
        let mut eval = eval();
        let v4 = &eval.variants[1];
        assert_eq!(eval.score(None, v4), (1, 2));
        assert_eq!(eval.remark().unwrap(), "v4 does worse than v3 on: email.");
        eval.key(KeyEvent::from(KeyCode::Down));
        let open = eval.key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(open, Some(Wish::Open("email".to_owned())));
        let differences = eval.key(KeyEvent::from(KeyCode::Char('d')));
        assert_eq!(differences, Some(Wish::Differences(Some(3), Some(4))));
        eval.state = State::Asking;
        assert_eq!(eval.key(KeyEvent::from(KeyCode::Enter)), Some(Wish::Start));
    }
}

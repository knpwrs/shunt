//! The pane picker: a fuzzy search over every pane in the session, in every tab.
//!
//! Matching runs against the hierarchical path `tab title/pane label`, so a query can name the tab,
//! the pane, or both at once (`srv/cl` finds Claude in the tab called server). The results are then
//! regrouped under their tabs for display, which is why scoring and layout are separated here: the
//! matcher ranks panes, and [`Row`] puts them back into the hierarchy the query flattened.

use fuzzy_matcher::{FuzzyMatcher, skim::SkimMatcherV2};

/// The character between the two halves of the path the matcher sees. It is one character so that
/// splitting the match offsets back into the two halves is a comparison rather than an arithmetic
/// puzzle.
const SEPARATOR: char = '/';

/// Where a pane is showing, which is worth saying beside its name because the picker reaches panes
/// that are running with nothing on screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PanePlacement {
    Main,
    Drawer,
    Hidden,
}

impl PanePlacement {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Drawer => "drawer",
            Self::Hidden => "hidden",
        }
    }
}

/// One pane offered to the picker, described by the caller so that this module never reaches into
/// the application's own structures.
#[derive(Clone, Debug)]
pub(crate) struct PaneCandidate {
    pub(crate) tab: usize,
    pub(crate) session: usize,
    pub(crate) tab_title: String,
    pub(crate) label: String,
    pub(crate) glyph: &'static str,
    pub(crate) color: ratatui::style::Color,
    pub(crate) placement: PanePlacement,
    pub(crate) attention: bool,
    /// The pane the keyboard is on right now, marked rather than preselected so that Enter always
    /// does what the list shows.
    pub(crate) current: bool,
}

impl PaneCandidate {
    fn haystack(&self) -> String {
        let mut text = String::with_capacity(self.tab_title.len() + 1 + self.label.len());
        text.push_str(&self.tab_title);
        text.push(SEPARATOR);
        text.push_str(&self.label);
        text
    }
}

/// A pane that survived the query, carrying the offsets to underline in each half of its path.
#[derive(Clone, Debug)]
pub(crate) struct PaneMatch {
    pub(crate) candidate: usize,
    pub(crate) title_matches: Vec<usize>,
    pub(crate) label_matches: Vec<usize>,
    score: i64,
}

/// A line of the picker's list. Every line can be chosen, so the selection is an index into the
/// rows; `Pane` carries an index into [`PanePicker::panes`] for the match it draws.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Row {
    Tab { tab: usize },
    Pane { index: usize },
}

/// What choosing the selected row means.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Selection {
    /// Go to the tab, leaving whatever it is showing where it is.
    Tab(usize),
    Pane {
        tab: usize,
        session: usize,
    },
}

pub(crate) struct PanePicker {
    query: String,
    candidates: Vec<PaneCandidate>,
    matcher: SkimMatcherV2,
    panes: Vec<PaneMatch>,
    rows: Vec<Row>,
    selected: usize,
}

impl PanePicker {
    pub(crate) fn new(candidates: Vec<PaneCandidate>) -> Self {
        let mut picker = Self {
            query: String::new(),
            candidates,
            // Smart case is what a one-line query wants: lowercase matches anything, and typing a
            // capital is taken as meaning it.
            matcher: SkimMatcherV2::default().smart_case(),
            panes: Vec::new(),
            rows: Vec::new(),
            selected: 0,
        };
        picker.refresh();
        picker
    }

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn panes(&self) -> &[PaneMatch] {
        &self.panes
    }

    /// The candidate behind a matched pane, for a renderer that has a [`PaneMatch`] in hand.
    pub(crate) fn candidate_of(&self, pane: &PaneMatch) -> &PaneCandidate {
        &self.candidates[pane.candidate]
    }

    pub(crate) fn tab_title(&self, tab: usize) -> &str {
        self.candidates
            .iter()
            .find(|candidate| candidate.tab == tab)
            .map_or("", |candidate| candidate.tab_title.as_str())
    }

    /// The offsets to underline in a tab's header, taken from its best-scoring pane so that a query
    /// naming the tab shows where it landed.
    pub(crate) fn tab_matches(&self, tab: usize) -> &[usize] {
        self.panes
            .iter()
            .find(|pane| self.candidates[pane.candidate].tab == tab)
            .map_or(&[], |pane| pane.title_matches.as_slice())
    }

    /// The row the selection sits on, which is what a scrolling window has to keep in view.
    pub(crate) const fn selected(&self) -> usize {
        self.selected
    }

    /// What choosing the selection means, or nothing when the query matched no pane.
    pub(crate) fn selection(&self) -> Option<Selection> {
        Some(match self.rows.get(self.selected)? {
            Row::Tab { tab } => Selection::Tab(*tab),
            Row::Pane { index } => {
                let candidate = &self.candidates[self.panes[*index].candidate];
                Selection::Pane {
                    tab: candidate.tab,
                    session: candidate.session,
                }
            }
        })
    }

    pub(crate) fn is_selected(&self, row: usize) -> bool {
        row == self.selected
    }

    /// Moves the selection, wrapping at both ends so that reaching the last row is one keypress
    /// from the first. Tab headers are in the run, so cycling walks the whole tree.
    pub(crate) fn move_selection(&mut self, down: bool) -> bool {
        if self.rows.len() < 2 {
            return false;
        }
        self.selected = if down {
            (self.selected + 1) % self.rows.len()
        } else if self.selected == 0 {
            self.rows.len() - 1
        } else {
            self.selected - 1
        };
        true
    }

    pub(crate) fn select(&mut self, row: usize) -> bool {
        if row >= self.rows.len() || row == self.selected {
            return false;
        }
        self.selected = row;
        true
    }

    /// Whether `tab` is the one the keyboard is on, for a header to mark itself with.
    pub(crate) fn tab_is_current(&self, tab: usize) -> bool {
        self.candidates
            .iter()
            .any(|candidate| candidate.tab == tab && candidate.current)
    }

    /// Replaces the panes on offer while keeping the query. A shell can exit under an open picker,
    /// and the indices it is holding would then name the wrong pane.
    pub(crate) fn reload(&mut self, candidates: Vec<PaneCandidate>) {
        self.candidates = candidates;
        self.refresh();
    }

    pub(crate) fn push(&mut self, character: char) -> bool {
        self.query.push(character);
        self.refresh();
        true
    }

    pub(crate) fn backspace(&mut self) -> bool {
        if self.query.pop().is_none() {
            return false;
        }
        self.refresh();
        true
    }

    pub(crate) fn clear_query(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.query.clear();
        self.refresh();
        true
    }

    /// Rescores every candidate and rebuilds the hierarchy. The selection returns to the top,
    /// because after a keystroke the list underneath it is a different list.
    fn refresh(&mut self) {
        let scored: Vec<PaneMatch> = self
            .candidates
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| self.score(index, candidate))
            .collect();

        // Tabs are ordered by their best pane, so the closest match leads whichever tab it is in,
        // and panes stay with the tab that owns them rather than interleaving by score.
        let mut tabs: Vec<usize> = Vec::new();
        for pane in &scored {
            let tab = self.candidates[pane.candidate].tab;
            if !tabs.contains(&tab) {
                tabs.push(tab);
            }
        }
        let best = |tab: usize| {
            scored
                .iter()
                .filter(|pane| self.candidates[pane.candidate].tab == tab)
                .map(|pane| pane.score)
                .max()
                .unwrap_or(i64::MIN)
        };
        tabs.sort_by_key(|&tab| (std::cmp::Reverse(best(tab)), tab));

        let mut ordered = Vec::with_capacity(scored.len());
        let mut rows = Vec::with_capacity(scored.len() + tabs.len());
        for tab in tabs {
            rows.push(Row::Tab { tab });
            let mut group: Vec<PaneMatch> = scored
                .iter()
                .filter(|pane| self.candidates[pane.candidate].tab == tab)
                .cloned()
                .collect();
            group.sort_by_key(|pane| {
                (
                    std::cmp::Reverse(pane.score),
                    self.candidates[pane.candidate].session,
                )
            });
            for pane in group {
                rows.push(Row::Pane {
                    index: ordered.len(),
                });
                ordered.push(pane);
            }
        }
        self.panes = ordered;
        self.rows = rows;
        // The top row is a tab header, and the usual reason to open the picker is to reach a pane.
        // Starting on the first pane keeps Enter meaning what it did before headers were choosable;
        // the header above it is one step up.
        self.selected = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Pane { .. }))
            .unwrap_or(0);
    }

    /// Scores one candidate against the query and splits the match offsets back across the
    /// separator. Skim reports offsets in characters, so the split compares against the tab title's
    /// character count rather than its length in bytes.
    fn score(&self, index: usize, candidate: &PaneCandidate) -> Option<PaneMatch> {
        let (score, offsets) = self
            .matcher
            .fuzzy_indices(&candidate.haystack(), &self.query)?;
        let boundary = candidate.tab_title.chars().count();
        let mut title_matches = Vec::new();
        let mut label_matches = Vec::new();
        for offset in offsets {
            if offset < boundary {
                title_matches.push(offset);
            } else if offset > boundary {
                label_matches.push(offset - boundary - 1);
            }
        }
        Some(PaneMatch {
            candidate: index,
            title_matches,
            label_matches,
            score,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn candidate(tab: usize, session: usize, title: &str, label: &str) -> PaneCandidate {
        PaneCandidate {
            tab,
            session,
            tab_title: title.to_owned(),
            label: label.to_owned(),
            glyph: "x",
            color: Color::Reset,
            placement: PanePlacement::Hidden,
            attention: false,
            current: false,
        }
    }

    fn sample() -> PanePicker {
        PanePicker::new(vec![
            candidate(0, 0, "1 editor", "nvim"),
            candidate(0, 1, "1 editor", "claude"),
            candidate(1, 0, "2 server", "zsh"),
            candidate(1, 1, "2 server", "cargo"),
        ])
    }

    fn pane(tab: usize, session: usize) -> Selection {
        Selection::Pane { tab, session }
    }

    fn selections(picker: &PanePicker) -> Vec<(usize, usize)> {
        picker
            .panes()
            .iter()
            .map(|pane| {
                let candidate = picker.candidate_of(pane);
                (candidate.tab, candidate.session)
            })
            .collect()
    }

    #[test]
    fn an_empty_query_offers_every_pane_in_its_natural_order() {
        let picker = sample();

        assert_eq!(selections(&picker), [(0, 0), (0, 1), (1, 0), (1, 1)]);
        // The first row is a tab header; the selection starts on the pane beneath it.
        assert_eq!(picker.selected(), 1);
        assert_eq!(picker.selection(), Some(pane(0, 0)));
    }

    // Every tab that keeps a pane gets a header, and its panes follow it rather than scattering
    // through the list by score.
    #[test]
    fn results_stay_grouped_under_their_tab() {
        let picker = sample();

        assert_eq!(
            picker.rows(),
            [
                Row::Tab { tab: 0 },
                Row::Pane { index: 0 },
                Row::Pane { index: 1 },
                Row::Tab { tab: 1 },
                Row::Pane { index: 2 },
                Row::Pane { index: 3 },
            ]
        );
    }

    #[test]
    fn a_query_narrows_to_the_matching_panes() {
        let mut picker = sample();

        for character in "clau".chars() {
            picker.push(character);
        }

        assert_eq!(selections(&picker), [(0, 1)]);
        assert_eq!(picker.rows(), [Row::Tab { tab: 0 }, Row::Pane { index: 0 }]);
    }

    // The path is what the matcher sees, so one query can name the tab and the pane at once.
    #[test]
    fn a_query_can_cross_the_tab_and_pane_halves() {
        let mut picker = sample();

        for character in "servcar".chars() {
            picker.push(character);
        }

        assert_eq!(selections(&picker), [(1, 1)]);
    }

    // Offsets come back against `tab title/pane label`, and each half has to underline its own.
    #[test]
    fn match_offsets_are_split_across_the_separator() {
        let mut picker = sample();

        for character in "edcl".chars() {
            picker.push(character);
        }

        let pane = &picker.panes()[0];
        assert_eq!(picker.candidate_of(pane).label, "claude");
        assert_eq!(pane.title_matches, [2, 3]);
        assert_eq!(pane.label_matches, [0, 1]);
    }

    #[test]
    fn a_query_nothing_matches_leaves_nothing_to_choose() {
        let mut picker = sample();

        for character in "qqqq".chars() {
            picker.push(character);
        }

        assert!(picker.panes().is_empty());
        assert!(picker.rows().is_empty());
        assert_eq!(picker.selection(), None);
        assert!(!picker.move_selection(true));
    }

    // Cycling walks the whole tree, headers included, and wraps at both ends.
    #[test]
    fn the_selection_wraps_through_headers_and_panes() {
        let mut picker = sample();

        picker.move_selection(false);
        assert_eq!(picker.selection(), Some(Selection::Tab(0)));
        picker.move_selection(false);
        assert_eq!(picker.selection(), Some(pane(1, 1)));
        picker.move_selection(true);
        assert_eq!(picker.selection(), Some(Selection::Tab(0)));
        picker.move_selection(true);
        assert_eq!(picker.selection(), Some(pane(0, 0)));
    }

    // A header is a destination of its own: go to that tab, without naming a pane in it.
    #[test]
    fn a_tab_header_can_be_chosen() {
        let mut picker = sample();

        for character in "serv".chars() {
            picker.push(character);
        }
        assert_eq!(picker.rows()[0], Row::Tab { tab: 1 });
        picker.select(0);

        assert_eq!(picker.selection(), Some(Selection::Tab(1)));
    }

    #[test]
    fn the_header_of_the_tab_the_keyboard_is_on_is_marked() {
        let mut candidates = vec![
            candidate(0, 0, "1 editor", "nvim"),
            candidate(1, 0, "2 server", "zsh"),
        ];
        candidates[1].current = true;
        let picker = PanePicker::new(candidates);

        assert!(!picker.tab_is_current(0));
        assert!(picker.tab_is_current(1));
    }

    // A keystroke replaces the list, so leaving the selection where it was would point it at an
    // unrelated pane.
    #[test]
    fn editing_the_query_returns_the_selection_to_the_top() {
        let mut picker = sample();
        picker.move_selection(true);
        assert_eq!(picker.selected(), 2);

        picker.push('c');

        assert_eq!(picker.selected(), 1);
        assert_eq!(picker.selection(), Some(pane(0, 1)));
    }

    #[test]
    fn backspace_and_clear_widen_the_list_again() {
        let mut picker = sample();
        for character in "clau".chars() {
            picker.push(character);
        }
        assert_eq!(picker.panes().len(), 1);

        picker.backspace();
        assert_eq!(picker.query(), "cla");

        assert!(picker.clear_query());
        assert_eq!(picker.panes().len(), 4);
        assert!(!picker.clear_query());
        assert!(!picker.backspace());
    }

    // The header underlines the offsets from the tab's best pane, so a tab that matched shows why.
    #[test]
    fn a_tab_header_underlines_what_the_query_found_in_it() {
        let mut picker = sample();

        for character in "serv".chars() {
            picker.push(character);
        }

        assert_eq!(picker.tab_title(1), "2 server");
        assert_eq!(picker.tab_matches(1), [2, 3, 4, 5]);
    }
}

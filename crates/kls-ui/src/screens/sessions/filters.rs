//! The filters above the session list, recorded and native sessions alike.

use super::{ListData, Screen, Source, agent_choices};
use crate::kit::field::{self, Field};
use crate::screens::native_sessions::Age;
use crate::{icons, kit};
use egui::Ui;

impl Screen {
    /// Search, source, node, agent, age and the crew grouping. The state
    /// pills and the counts are the list's own.
    pub(super) fn filters_ui(&mut self, ui: &mut Ui, data: &ListData) {
        Field::search("Search title, agent or directory").text(ui, &mut self.filter);
        ui.add_space(2.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            field::bar(ui, |ui| {
                let mut nodes = vec![(String::new(), "All".to_string())];
                nodes.extend(data.nodes.iter().map(|n| (n.id.clone(), n.name.clone())));
                Field::new("Node").fallback("Removed node").filter(
                    ui,
                    &mut self.node_filter,
                    &String::new(),
                    &nodes,
                );
                let agents = agent_choices(&data.rows);
                if agents.len() > 1 || !self.agent_filter.is_empty() {
                    let mut all = vec![(String::new(), "All".to_string())];
                    all.extend(agents.into_iter().map(|a| (a.clone(), a)));
                    let gone = self.agent_filter.clone();
                    Field::new("Agent").fallback(gone).filter(
                        ui,
                        &mut self.agent_filter,
                        &String::new(),
                        &all,
                    );
                }
                let sources = [
                    (Source::All, "All"),
                    (Source::Console, "Console"),
                    (Source::Run, "Runs"),
                    (Source::Worker, "Workers"),
                    (Source::Host, "Host"),
                ];
                Field::new("Source").filter(ui, &mut self.source, &Source::All, &sources);
                let ages = [Age::Any, Age::Day, Age::Week, Age::Month].map(|a| (a, a.label()));
                Field::new("Age").filter(ui, &mut self.age, &Age::Any, &ages);
                let crew = icons::label(icons::USERS_THREE, "By crew");
                if kit::toggle_chip(ui, &crew, self.by_crew).clicked() {
                    self.by_crew = !self.by_crew;
                }
            });
        });
    }

    /// "2 filters on". The state pills always pick one, so they do not count.
    pub(super) fn filters_line(&self) -> String {
        let on = [
            !self.filter.trim().is_empty(),
            !self.node_filter.is_empty(),
            !self.agent_filter.is_empty(),
            self.source != Source::All,
            self.age != Age::Any,
        ];
        filters_on(on.into_iter().filter(|x| *x).count())
    }
}

fn filters_on(n: usize) -> String {
    match n {
        0 => "No filters on".into(),
        1 => "1 filter on".into(),
        n => format!("{n} filters on"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn filters_are_counted_in_words() {
        let all = [0, 1, 3].map(super::filters_on);
        assert_eq!(all, ["No filters on", "1 filter on", "3 filters on"]);
    }
}

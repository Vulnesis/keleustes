//! The ribbon under the top bar: what keeps Keleustes from running work, and
//! the buttons that help (`kls_core::operability`). Nothing while it can.

use crate::model::{Model, Notice};
use crate::screens::harness_picker;
use crate::theme::{palette, primary_button};
use crate::{Screen, icons, kit};
use egui::RichText;
use kls_core::operability::State;

#[derive(Clone, Debug, PartialEq)]
enum Act {
    SetUp,
    Rejoin(String),
    Broker,
    Provider,
    LocalModel,
}

impl Act {
    fn label(&self) -> &'static str {
        match self {
            Act::SetUp => "Set up belai",
            Act::Rejoin(_) => "Rejoin",
            Act::Broker => "Run the model broker",
            Act::Provider => "Add a provider",
            Act::LocalModel => "Get a local model",
        }
    }

    fn run(self, model: &Model) {
        match self {
            Act::SetUp => harness_picker::set_up(model),
            Act::Rejoin(node) => model.notify(Notice::Rejoin(node)),
            Act::Broker => model.notify(Notice::Launch),
            Act::Provider => model.go(Screen::Vault, None),
            Act::LocalModel => model.go(Screen::Models, None),
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Words {
    /// Nothing runs: red. Else amber.
    error: bool,
    busy: bool,
    title: String,
    detail: String,
    acts: Vec<Act>,
}

fn words(s: &State) -> Option<Words> {
    let no_model = "belai has no model to work with.";
    Some(match s {
        State::Ready => return None,
        State::Recovering(what) => Words {
            busy: true,
            title: what.clone(),
            ..Default::default()
        },
        State::NoHarness { why, rejoin } => Words {
            error: true,
            title: "Keleustes cannot operate until a harness is connected.".into(),
            detail: why.clone(),
            acts: vec![rejoin.clone().map_or(Act::SetUp, Act::Rejoin)],
            ..Default::default()
        },
        State::NoBroker { here: true } => Words {
            title: no_model.into(),
            detail: "Run the model broker to use a local one, or add a provider.".into(),
            acts: vec![Act::Broker, Act::Provider],
            ..Default::default()
        },
        State::NoBroker { here: false } => Words {
            title: no_model.into(),
            detail: "Add a provider, or a model broker on another machine.".into(),
            acts: vec![Act::Provider],
            ..Default::default()
        },
        State::ModelLoading => Words {
            busy: true,
            title: "The local model is loading…".into(),
            ..Default::default()
        },
        State::NoModel => Words {
            title: no_model.into(),
            detail:
                "The model broker is running: download and run a local model, or add a provider."
                    .into(),
            acts: vec![Act::LocalModel, Act::Provider],
            ..Default::default()
        },
    })
}

pub fn show(ui: &mut egui::Ui, model: &Model, state: &State) {
    if let Some(act) = words(state).and_then(|w| panel(ui, w)) {
        act.run(model);
    }
}

fn panel(ui: &mut egui::Ui, w: Words) -> Option<Act> {
    let p = palette(ui.ctx());
    let edge = if w.error { p.red } else { p.amber };
    let mut clicked = None;
    egui::Panel::top("operability")
        .frame(
            egui::Frame::new()
                .fill(p.panel.lerp_to_gamma(edge, 0.14))
                .inner_margin(egui::Margin::symmetric(24, 8)),
        )
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if w.busy {
                    ui.spinner();
                } else {
                    ui.label(RichText::new(icons::WARNING).size(16.0).color(edge));
                }
                ui.label(RichText::new(&w.title).strong().color(edge));
                if !w.detail.is_empty() {
                    ui.label(RichText::new(&w.detail).color(p.text));
                }
                for (i, act) in w.acts.into_iter().enumerate() {
                    let hit = if i == 0 {
                        primary_button(ui, act.label())
                    } else {
                        kit::ghost_button(ui, act.label())
                    };
                    if hit.clicked() {
                        clicked = Some(act);
                    }
                }
            });
        });
    clicked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_says_what_helps() {
        assert_eq!(words(&State::Ready), None);
        let none = |rejoin: Option<&str>| {
            words(&State::NoHarness {
                why: "belai is not installed".into(),
                rejoin: rejoin.map(Into::into),
            })
            .unwrap()
        };
        assert!(none(None).error && none(None).title.contains("cannot operate"));
        assert_eq!(none(None).acts, [Act::SetUp]);
        assert_eq!(none(Some("n1")).acts, [Act::Rejoin("n1".into())]);
        let acts = |s: State| {
            let w = words(&s).unwrap();
            assert!(!w.error, "{s:?} is a warning");
            w.acts
        };
        let broker = |here| State::NoBroker { here };
        assert_eq!(acts(broker(true)), [Act::Broker, Act::Provider]);
        assert_eq!(acts(broker(false)), [Act::Provider]);
        assert_eq!(acts(State::NoModel), [Act::LocalModel, Act::Provider]);
        assert!(acts(State::ModelLoading).is_empty());
        assert!(acts(State::Recovering("Installing belai…".into())).is_empty());
    }
}

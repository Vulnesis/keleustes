//! The top bar's "Relaunch to use 0.5.0" (docs/updates.md). One click when
//! nothing is running; a question first when workflow steps would start again.

use crate::icons;
use crate::kit::dialog::{Act, Dialog, Foot};
use crate::loader::Loader;
use crate::model::Model;
use crate::theme;
use kls_core::updates::{self, Item, View};
use std::sync::{Arc, Mutex};

pub struct Relaunch {
    view: Loader<View>,
    /// The relaunch that waits for a yes, and how many steps it repeats.
    ask: Arc<Mutex<Option<(Item, usize)>>>,
}

/// What the question says.
fn question(steps: usize) -> String {
    let (n, verb, them) = match steps {
        1 => ("1 workflow step".to_string(), "is", "it starts"),
        n => (format!("{n} workflow steps"), "are", "they start"),
    };
    format!(
        "{n} {verb} running. After the relaunch {them} again from the beginning. \
         Sessions on your hosts keep running and reconnect."
    )
}

async fn go(m: &Model, i: &Item, steps: usize) -> anyhow::Result<()> {
    updates::handoff::prepare(m.core(), i).await?;
    updates::record_relaunch(m.core(), i.target(), steps).await?;
    m.relaunch(i.found.path.clone());
    Ok(())
}

impl Relaunch {
    pub fn new(model: &Model) -> Self {
        Self {
            view: Loader::new(model, &["update.", "host.", "node."], |core| async move {
                Ok(updates::view(&core).await)
            }),
            ask: Arc::default(),
        }
    }

    /// The button, while a newer Keleustes than the running one is ready.
    pub fn button(&self, ui: &mut egui::Ui, model: &Model) {
        let Some(v) = self.view() else { return };
        let Some(i) = v.relaunch().cloned() else {
            return;
        };
        let pal = theme::palette(ui.ctx());
        let text = format!("Relaunch to use {}", i.target());
        let b = egui::Button::new(
            egui::RichText::new(icons::label(icons::ARROWS_CLOCKWISE, &text)).color(pal.gold_text),
        )
        .fill(pal.gold_wash)
        .stroke(egui::Stroke::new(1.0, pal.gold));
        let hover = format!(
            "Keleustes {} is running. It closes and opens again on {}.",
            i.running,
            i.target()
        );
        if ui.add(b).on_hover_text(hover).clicked() {
            self.click(model, i);
        }
        ui.add_space(8.0);
    }

    /// Updates on this machine, for the Fleet screen too.
    pub fn view(&self) -> Option<View> {
        self.view.get()?.ok()
    }

    /// Relaunches into `i`, asking first when steps are running.
    pub fn click(&self, model: &Model, i: Item) {
        let ask = self.ask.clone();
        model.act(move |m| async move {
            match updates::steps_to_repeat(m.core()).await? {
                0 => go(&m, &i, 0).await?,
                n => *ask.lock().unwrap() = Some((i, n)),
            }
            Ok(None)
        });
    }

    pub fn dialog(&self, ctx: &egui::Context, model: &Model) {
        let Some((i, steps)) = self.ask.lock().unwrap().clone() else {
            return;
        };
        let title = format!("Relaunch to use {}?", i.target());
        let act = Dialog::new("relaunch", icons::ARROWS_CLOCKWISE, &title)
            .width(480.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    ui.label(question(steps));
                });
                d.foot(Foot::new("Relaunch now"))
            });
        match act {
            Act::None => return,
            Act::Go => model.act(move |m| async move {
                go(&m, &i, steps).await?;
                Ok(None)
            }),
            _ => {}
        }
        *self.ask.lock().unwrap() = None;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_question_counts_the_steps() {
        assert!(
            super::question(1)
                .starts_with("1 workflow step is running. After the relaunch it starts")
        );
        assert!(
            super::question(3)
                .starts_with("3 workflow steps are running. After the relaunch they start")
        );
    }
}

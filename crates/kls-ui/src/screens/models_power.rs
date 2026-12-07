//! Freeing what brokers hold (`kls_core::llm::power`): stop one model, every
//! model on a broker or on all of them, or a broker with its models. The
//! broker on this machine can also be started, and stopped when it is not
//! linked.

use super::{BrokerView, Data, Screen};
use crate::icons;
use crate::kit;
use crate::kit::dialog::{self, Act};
use crate::model::{Model, Notice};
use crate::theme::palette;
use egui::RichText;
use kls_core::llm::local::{self, Local};
use kls_core::llm::power;

/// A stop waiting for its confirmation.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Ask {
    /// Every model on these brokers: (id, name).
    Free(Vec<(String, String)>),
    Stop {
        id: String,
        name: String,
    },
    /// The broker on this machine, which is not linked here.
    StopHere,
}

/// What the broker on this machine says about itself, None without one.
pub(super) async fn here() -> anyhow::Result<Option<Local>> {
    let l = tokio::task::spawn_blocking(|| local::find().and_then(|e| local::status(&e).ok()));
    Ok(l.await?)
}

/// Which controls a broker gets: (free memory, stop, start).
fn controls(b: &BrokerView, here: Option<&Local>) -> (bool, bool, bool) {
    let here = here.filter(|l| l.node_id == b.id);
    (
        b.online && !b.status.servers.is_empty(),
        b.online || here.is_some_and(|l| l.active),
        !b.online && here.is_some_and(|l| l.installed && !l.active),
    )
}

/// The broker here when it runs and is none of the listed ones.
fn unlisted<'a>(brokers: &[BrokerView], here: Option<&'a Local>) -> Option<&'a Local> {
    here.filter(|l| l.active && !brokers.iter().any(|b| b.id == l.node_id))
}

impl Screen {
    fn here(&self) -> Option<Local> {
        self.here.get().and_then(|r| r.ok()).flatten()
    }

    /// "Free all memory", over the list of brokers.
    pub(super) fn free_all_button(&mut self, ui: &mut egui::Ui, data: &Data) {
        let busy: Vec<_> = data
            .brokers
            .iter()
            .filter(|b| controls(b, None).0)
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect();
        if busy.len() > 1 && kit::ghost_button(ui, "Free memory on all").clicked() {
            self.ask = Some(Ask::Free(busy));
        }
    }

    pub(super) fn broker_buttons(&mut self, ui: &mut egui::Ui, model: &Model, b: &BrokerView) {
        let here = self.here();
        let (free, stop, start) = controls(b, here.as_ref());
        if free
            && kit::ghost_button(ui, "Free memory")
                .on_hover_text("Stop every model on this broker; the broker stays linked")
                .clicked()
        {
            self.ask = Some(Ask::Free(vec![(b.id.clone(), b.name.clone())]));
        }
        if stop && kit::danger_button(ui, &icons::label(icons::POWER, "Stop broker")).clicked() {
            self.ask = Some(Ask::Stop {
                id: b.id.clone(),
                name: b.name.clone(),
            });
        }
        if start
            && let Some(l) = here
            && kit::ghost_button(ui, &icons::label(icons::PLAY, "Start broker")).clicked()
        {
            let again = self.here.kicker();
            model.act(move |_| async move {
                let r = power::start_local(l).await;
                again();
                r.map(|_| Some(Notice::Info("broker started".into())))
            });
        }
    }

    pub(super) fn stop_model_button(
        &self,
        ui: &mut egui::Ui,
        model: &Model,
        b: &BrokerView,
        provider: &str,
    ) {
        if b.online
            && kit::ghost_button(ui, &icons::label(icons::STOP, "Stop"))
                .on_hover_text("Stop this model's server and free its memory")
                .clicked()
        {
            let (node, id) = (b.id.clone(), provider.to_string());
            model.act(move |m| async move {
                power::stop_server(m.core(), &node, &id).await?;
                Ok(Some(Notice::Info(format!("stopping {id}"))))
            });
        }
    }

    /// A broker that runs here without a link: revoked, or joined to another
    /// Keleustes. It may still hold a model.
    pub(super) fn unlisted_ui(&mut self, ui: &mut egui::Ui, data: &Data) {
        let here = self.here();
        if unlisted(&data.brokers, here.as_ref()).is_none() {
            return;
        }
        let p = palette(ui.ctx());
        kit::card(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                kit::dot(ui, p.amber);
                ui.label(RichText::new("This machine").strong());
                ui.label(
                    RichText::new("A broker runs here that is not one of yours. It may hold a model in memory.")
                        .color(p.muted),
                );
                if kit::danger_button(ui, &icons::label(icons::POWER, "Stop broker")).clicked() {
                    self.ask = Some(Ask::StopHere);
                }
            });
        });
        ui.add_space(6.0);
    }

    pub(super) fn power_dialog(&mut self, ctx: &egui::Context, model: &Model) {
        let Some(ask) = self.ask.clone() else { return };
        let (title, verb, text) = match &ask {
            Ask::Free(b) if b.len() == 1 => (
                format!("Free memory on {}?", b[0].1),
                "Stop models",
                "Every model on it stops and its providers turn off. Requests in progress fail. The broker stays linked.",
            ),
            Ask::Free(b) => (
                format!("Free memory on {} brokers?", b.len()),
                "Stop models",
                "Every model on them stops and their providers turn off. Requests in progress fail. The brokers stay linked.",
            ),
            Ask::Stop { name, .. } => (
                format!("Stop {name}?"),
                "Stop broker",
                "Its models stop first, then the broker. Requests and downloads in progress fail, and its providers turn off. To start it again, run kls-broker service start on that machine.",
            ),
            Ask::StopHere => (
                "Stop the broker on this machine?".to_string(),
                "Stop broker",
                "Its models stop with it. Whoever uses it through another Keleustes loses it too.",
            ),
        };
        match dialog::confirm(ctx, "broker_power", icons::POWER, &title, verb, |ui| {
            ui.label(text);
        }) {
            Act::None => return,
            Act::Go => {
                let here = self.here();
                let again = self.here.kicker();
                model.act(move |m| async move {
                    let r = send(m.core(), ask, here).await;
                    again();
                    r.map(|t| Some(Notice::Info(t)))
                });
            }
            _ => {}
        }
        self.ask = None;
    }
}

async fn send(core: &kls_core::Core, ask: Ask, here: Option<Local>) -> anyhow::Result<String> {
    match ask {
        Ask::Free(brokers) => {
            let (mut n, mut failed) = (0, Vec::new());
            for (id, name) in brokers {
                match power::free(core, &id).await {
                    Ok(k) => n += k,
                    Err(e) => failed.push(format!("{name}: {e:#}")),
                }
            }
            anyhow::ensure!(failed.is_empty(), "{}", failed.join("; "));
            Ok(format!("stopping {n} model server(s)"))
        }
        Ask::Stop { id, name } => {
            power::stop_broker(core, &id, here).await?;
            Ok(format!("stopping {name} and its models"))
        }
        Ask::StopHere => {
            let l = here.ok_or_else(|| anyhow::anyhow!("no broker on this machine"))?;
            power::stop_local(l).await?;
            Ok("the broker on this machine stopped".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kls_core::llm::status::{BrokerStatus, ModelServer};

    fn broker(online: bool, servers: usize) -> BrokerView {
        BrokerView {
            id: "b1".into(),
            name: "gpu box".into(),
            online,
            at: 0,
            status: BrokerStatus {
                servers: vec![ModelServer::default(); servers],
                ..Default::default()
            },
            caps: Default::default(),
        }
    }

    fn local(node: &str, active: bool) -> Local {
        Local {
            exe: "kls-broker".into(),
            node_id: node.into(),
            active,
            installed: true,
        }
    }

    #[test]
    fn a_broker_offers_what_can_reach_it() {
        assert_eq!(controls(&broker(true, 1), None), (true, true, false));
        assert_eq!(controls(&broker(true, 0), None), (false, true, false));
        // Offline elsewhere: nothing here reaches it.
        assert_eq!(controls(&broker(false, 1), None), (false, false, false));
        let off = broker(false, 1);
        // Offline on this machine: its service can be stopped or started.
        assert_eq!(
            controls(&off, Some(&local("b1", true))),
            (false, true, false)
        );
        assert_eq!(
            controls(&off, Some(&local("b1", false))),
            (false, false, true)
        );
        assert_eq!(
            controls(&off, Some(&local("b2", true))),
            (false, false, false)
        );
    }

    #[test]
    fn a_revoked_broker_still_running_here_is_shown() {
        let l = local("gone", true);
        assert!(unlisted(&[broker(true, 0)], Some(&l)).is_some());
        assert!(unlisted(&[broker(true, 0)], Some(&local("b1", true))).is_none());
        assert!(unlisted(&[], Some(&local("gone", false))).is_none());
    }
}

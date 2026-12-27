//! Menus to choose a model and how hard it thinks.

use super::*;
use agent_hub::agent::Choice;
use gpui_kit::Anchor;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};

/// What each agent offers, for all menus of the window.
pub struct Models {
    asks: UnboundedSender<Ask>,
    known: HashMap<&'static str, Result<Vec<ModelInfo>, String>>,
    waiting: HashSet<&'static str>,
}

impl Models {
    pub fn new(asks: UnboundedSender<Ask>) -> Self {
        Self { asks, known: HashMap::new(), waiting: HashSet::new() }
    }

    /// Asks for an agent's models, unless they are here or on their way.
    pub fn look(&mut self, p: Provider) {
        if !matches!(self.known.get(p.as_str()), Some(Ok(_))) && self.waiting.insert(p.as_str()) {
            let _ = self.asks.send(Ask::Models(p));
        }
    }

    pub fn found(&mut self, p: Provider, result: Result<Vec<ModelInfo>, String>) {
        self.waiting.remove(p.as_str());
        self.known.insert(p.as_str(), result);
    }

    fn of(&self, p: Provider) -> &[ModelInfo] {
        self.known.get(p.as_str()).and_then(|r| r.as_ref().ok()).map_or(&[], Vec::as_slice)
    }

    /// The model as the agent calls it, for people.
    pub fn name(&self, p: Provider, choice: &Choice) -> Option<String> {
        let (model, _) = find(self.of(p), choice);
        model.map(|m| m.name.clone()).or(choice.model.clone())
    }
}

/// The chosen model among those on offer, and its effort. Antigravity also takes both in one name.
fn find<'a>(all: &'a [ModelInfo], choice: &Choice) -> (Option<&'a ModelInfo>, Option<String>) {
    let Some(id) = choice.model.as_deref() else { return (None, choice.effort.clone()) };
    // The first that has it as its other name is the current one.
    let named = |id: &str| {
        all.iter().find(|m| m.id == id).or_else(|| all.iter().find(|m| m.same_as.as_deref() == Some(id)))
    };
    if let Some(m) = named(id) {
        return (Some(m), choice.effort.clone());
    }
    let parts = id.rsplit_once('-').and_then(|(id, effort)| Some((named(id)?, effort)));
    match parts.filter(|(m, effort)| m.efforts.iter().any(|e| e == effort)) {
        Some((m, effort)) => (Some(m), choice.effort.clone().or(Some(effort.to_owned()))),
        None => (None, choice.effort.clone()),
    }
}

/// This model instead. The effort stays, or becomes the highest if the model has none like it.
fn switch(m: &ModelInfo, effort: Option<String>) -> Choice {
    let effort =
        effort.and_then(|e| if m.efforts.contains(&e) { Some(e) } else { m.efforts.last().cloned() });
    Choice { model: Some(m.id.clone()), effort }
}

fn effort_name(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra high".into(),
        e => e[..1].to_uppercase() + &e[1..],
    }
}

/// Where the menus are, and what they say there.
pub struct Place {
    pub anchor: Anchor,
    /// The first entry, which leaves the choice to the agent. A conversation that has begun has none.
    pub own: Option<&'static str>,
    /// Above the entries.
    pub note: Option<&'static str>,
    pub effort: bool,
    pub off: bool,
}

type Pick = Rc<dyn Fn(Choice, &mut Window, &mut App)>;

/// The two menus. `pick` hears of a new choice.
pub fn menus(
    models: &Entity<Models>,
    p: Provider,
    choice: &Choice,
    place: Place,
    pick: impl Fn(Choice, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let state = models.read(cx);
    let (chosen, effort) = find(state.of(p), choice);
    let pick: Pick = Rc::new(pick);
    let own = place.own;
    let label = state.name(p, choice).unwrap_or_else(|| own.unwrap_or("Default model").into());
    let button = |id: &'static str, label: String| {
        second(id, cx).small().label(plain(&label)).dropdown_caret(true).disabled(place.off)
    };
    let entry = {
        let (now, effort) = (chosen.map(|m| m.id.clone()), effort.clone());
        let pick = pick.clone();
        move |m: &ModelInfo| {
            let new = switch(m, effort.clone());
            let pick = pick.clone();
            PopupMenuItem::new(plain(&m.name))
                .checked(now.as_ref() == Some(&m.id))
                .on_click(move |_, window, cx| pick(new.clone(), window, cx))
        }
    };
    let models_menu = {
        let (models, pick, none) = (models.clone(), pick.clone(), choice.model.is_none());
        move |mut menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
            if let Some(note) = place.note {
                menu = menu.label(note);
            }
            if let Some(own) = own {
                let pick = pick.clone();
                let own = PopupMenuItem::new(own).checked(none);
                menu = menu.item(own.on_click(move |_, window, cx| pick(Choice::default(), window, cx)));
            }
            let all = match models.read(cx).known.get(p.as_str()) {
                Some(Ok(all)) => all.clone(),
                Some(Err(why)) => {
                    let models = models.clone();
                    let again = PopupMenuItem::new("Try again");
                    return menu
                        .label(format!("{} did not tell its models: {}", agent(p), plain(why)))
                        .item(again.on_click(move |_, _, cx| models.update(cx, |m, _| m.look(p))));
                }
                None => return menu.label("Asking for the models. Open this again in a moment."),
            };
            for m in all.iter().filter(|m| !m.older) {
                menu = menu.item(entry(m));
            }
            let older: Vec<_> = all.into_iter().filter(|m| m.older).collect();
            if older.is_empty() {
                return menu;
            }
            let entry = entry.clone();
            menu.separator().submenu("Older models", window, cx, move |menu, _, _| {
                older.iter().fold(menu, |menu, m| menu.item(entry(m)))
            })
        }
    };
    let efforts = chosen.map(|m| m.efforts.clone()).filter(|e| place.effort && !e.is_empty());
    h_flex()
        .gap_2()
        .child(
            button(if own.is_some() { "new-model" } else { "model" }, label)
                .dropdown_menu_with_anchor(place.anchor, models_menu),
        )
        .children(efforts.map(|efforts| {
            let label =
                effort.as_deref().map_or("Default effort".into(), |e| format!("{} effort", effort_name(e)));
            let model = chosen.map(|m| m.id.clone());
            button(if own.is_some() { "new-effort" } else { "effort" }, label).dropdown_menu_with_anchor(
                place.anchor,
                move |mut menu, _, _| {
                    if let Some(note) = place.note {
                        menu = menu.label(note);
                    }
                    for e in &efforts {
                        let new = Choice { model: model.clone(), effort: Some(e.clone()) };
                        let pick = pick.clone();
                        let item = PopupMenuItem::new(effort_name(e)).checked(effort.as_ref() == Some(e));
                        menu = menu.item(item.on_click(move |_, window, cx| pick(new.clone(), window, cx)));
                    }
                    menu
                },
            )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, efforts: &[&str], same_as: Option<&str>) -> ModelInfo {
        let efforts = efforts.iter().map(|e| (*e).to_owned()).collect();
        let same_as = same_as.map(str::to_owned);
        ModelInfo { id: id.into(), name: id.to_uppercase(), about: None, efforts, older: false, same_as }
    }

    fn choice(model: &str, effort: Option<&str>) -> Choice {
        Choice { model: Some(model.into()), effort: effort.map(str::to_owned) }
    }

    #[test]
    fn a_model_is_found_by_any_of_its_names() {
        let all = [model("neon", &["low", "high"], None), model("opus", &["low"], Some("claude-opus-9"))];
        let found = |c: Choice| {
            let (m, effort) = find(&all, &c);
            (m.map(|m| m.id.as_str()), effort)
        };
        assert_eq!(found(choice("neon", None)), (Some("neon"), None));
        assert_eq!(found(choice("neon-high", None)), (Some("neon"), Some("high".into())));
        assert_eq!(found(choice("neon-high", Some("low"))), (Some("neon"), Some("low".into())));
        assert_eq!(found(choice("claude-opus-9", None)), (Some("opus"), None));
        assert_eq!(found(choice("neon-max", None)), (None, None));
        assert_eq!(found(Choice::default()), (None, None));
    }

    #[test]
    fn the_effort_stays_if_the_new_model_has_it() {
        let m = model("m", &["low", "high"], None);
        assert_eq!(switch(&m, Some("low".into())), choice("m", Some("low")));
        assert_eq!(switch(&m, Some("max".into())), choice("m", Some("high")));
        assert_eq!(switch(&m, None), choice("m", None));
        assert_eq!(switch(&model("n", &[], None), Some("low".into())), choice("n", None));
    }
}

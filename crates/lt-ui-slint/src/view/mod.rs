//! The Slint window: shows the view of the presenter in plain words and turns what the user
//! does into commands. What only the window knows, such as the open page, is in [`Local`].

mod add;
mod choices;
mod main;
mod settings;
mod wizard;
pub mod words;

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;
use tokio::sync::watch;

use crate::presenter::{Addition, Command, View};
use crate::texts::Texts;

// Generated code.
#[allow(clippy::pedantic)]
mod ui {
    slint::include_modules!();
}
#[cfg(any(not(target_os = "linux"), test))]
pub use ui::TrayIcon;
use ui::{AppState, Page, Question};
pub use ui::{AppWindow, T};

#[derive(Default)]
struct Local {
    view: View,
    page: Page,
    /// The row whose other settings are open.
    open_row: Option<String>,
    form: add::Form,
    /// The key that gets a new value.
    replacing: Option<String>,
    /// Of a key to add.
    key_name: String,
    /// What to do if the user agrees.
    asked: Option<(Question, Command)>,
}

impl Local {
    /// The page that has to be seen now.
    fn settle(&mut self) {
        let added = matches!(
            self.view.addition,
            Addition::Added(_) | Addition::Refused(_)
        );
        self.page = match self.page {
            _ if self.view.wizard.is_some() => Page::Wizard,
            Page::Main if added => Page::Add,
            Page::Wizard => Page::Main,
            page => page,
        };
    }
}

/// Lives on the Slint thread.
pub struct Screen {
    window: slint::Weak<AppWindow>,
    texts: &'static Texts,
    commands: Box<dyn Fn(Command)>,
    local: RefCell<Local>,
}

impl Screen {
    pub fn new(
        w: &AppWindow,
        texts: &'static Texts,
        commands: impl Fn(Command) + 'static,
    ) -> Rc<Self> {
        let screen = Rc::new(Self {
            window: w.as_weak(),
            texts,
            commands: Box::new(commands),
            local: RefCell::default(),
        });
        w.global::<T>()
            .on_t(|name| texts.get(&name).unwrap_or_default().into());
        w.global::<T>()
            .on_find(|names, typed| choices::find(&names, &typed));
        let state = w.global::<AppState>();
        let s = screen.clone();
        state.on_open(move |page| s.open(page));
        let s = screen.clone();
        state.on_answer(move |yes| {
            let mut asked = None;
            s.change(|local| asked = local.asked.take());
            if let Some((_, command)) = asked.filter(|_| yes) {
                s.send(command);
            }
        });
        main::connect(w, &screen);
        add::connect(w, &screen);
        wizard::connect(w, &screen);
        settings::connect(w, &screen);
        screen.render();
        screen
    }

    /// Shows every later view, until the presenter is gone.
    pub async fn follow(self: Rc<Self>, mut views: watch::Receiver<View>) {
        loop {
            let view = views.borrow_and_update().clone();
            self.show(view);
            if views.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn show(&self, view: View) {
        self.change(|local| local.view = view);
    }

    fn send(&self, command: Command) {
        (self.commands)(command);
    }

    fn change(&self, change: impl FnOnce(&mut Local)) {
        {
            let mut local = self.local.borrow_mut();
            let page = local.page;
            change(&mut local);
            local.settle();
            if local.page != page {
                // Went with the fields.
                local.form = add::Form::default();
                local.key_name.clear();
                local.replacing = None;
            }
        }
        self.render();
    }

    fn open(&self, page: Page) {
        let seen = {
            let local = self.local.borrow();
            local.page == Page::Add && local.view.addition != Addition::None
        };
        self.change(|local| {
            if seen {
                // Until the presenter confirms it.
                local.view.addition = Addition::None;
            }
            local.page = page;
        });
        if seen {
            self.send(Command::AdditionSeen);
        }
    }

    /// Sends `command` once the user agrees.
    fn ask(&self, title: &str, text: &str, action: &str, command: Command) {
        let question = Question {
            title: title.into(),
            text: text.into(),
            action: action.into(),
        };
        self.change(|local| local.asked = Some((question, command)));
    }

    fn render(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let local = self.local.borrow();
        main::show(&w, self.texts, &local);
        add::show(&w, self.texts, &local);
        wizard::show(&w, self.texts, &local);
        settings::show(&w, self.texts, &local);
        let state = w.global::<AppState>();
        let question = local.asked.as_ref().map(|(question, _)| question.clone());
        let applications = &local.view.untranslated_voice;
        state.set_voice_warning(if applications.is_empty() {
            "".into()
        } else {
            words::voice(self.texts, applications).into()
        });
        state.set_microphone_on(local.view.microphone_in_use);
        state.set_question(question.unwrap_or_default());
        state.set_page(local.page);
    }
}

#[cfg(test)]
mod tests;

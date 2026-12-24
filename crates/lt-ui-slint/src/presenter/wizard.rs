//! The setup wizard: the questions of `lt setup`, answered step by step. Only a pasted key is
//! saved before the last answer.

use lt_engine::Credential;
use lt_engine::api::{
    ApiError, SETUP_PROFILE, SETUP_SPEAK_DEVICE, SETUP_SPEAK_DIRECTION, Setup, Speech,
};
use lt_engine::config::{Direction, Tier};
use lt_engine::ports::{Endpoint, EndpointKind};
use lt_engine::provider::{Language, TargetLanguages};

use super::known::{Known, listed};
use super::model::{KeyCheck, KeyVerdict};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Only for another profile.
    Name,
    Key,
    Languages,
    /// The output, and whether the voice may go out untranslated.
    Output,
    Finish,
}

/// What the wizard shows; the choices of devices and stored keys are in the view.
#[derive(Debug, Clone, PartialEq)]
// Independent answers and facts, not states.
#[allow(clippy::struct_excessive_bools)]
pub struct Wizard {
    pub step: Step,
    /// Next, or saving the setup, is possible.
    pub can_continue: bool,
    pub can_go_back: bool,
    pub profile: String,
    pub name_taken: bool,
    pub key: KeyChoice,
    /// Of the chosen key.
    pub tier: Option<Tier>,
    /// What the provider translates into; empty when any code is accepted.
    pub languages: Vec<Language>,
    pub my_language: Option<String>,
    /// Translate the user's speech for others.
    pub speech: bool,
    pub their_language: String,
    pub microphone: Option<String>,
    pub output: Option<String>,
    /// "If translation fails, the other side hears your voice"; `None` without speech.
    pub untranslated_voice: Option<bool>,
    /// The audio server is unavailable.
    pub audio_error: Option<ApiError>,
    /// Looking for devices again.
    pub searching: bool,
    pub saving: bool,
    /// The setup will stop the current run.
    pub stops_run: bool,
    /// Why the setup failed.
    pub error: Option<ApiError>,
    pub finish: Option<Finish>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyChoice {
    /// Being looked for or checked.
    Checking,
    /// No stored key can be used.
    None,
    Key {
        name: String,
        check: KeyCheck,
    },
}

/// What to pick in the messenger or player, by description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
    pub speaker: String,
    pub microphone: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub enum Answer {
    Name(String),
    StoredKey(String),
    PastedKey {
        tier: Tier,
        value: Credential,
    },
    /// Allows the chosen key for the changed endpoint.
    ApproveKey,
    MyLanguage(String),
    Speech(bool),
    TheirLanguage(String),
    Microphone(String),
    Output(String),
    UntranslatedVoice(bool),
    SearchDevices,
    /// The next step; the setup itself after the output.
    Next,
    Back,
    /// Starts the profile that was set up.
    Start,
}

/// What an answer asks the presenter to do.
pub(super) enum Action {
    CheckKey(String),
    PasteKey {
        tier: Tier,
        value: Credential,
        /// The key just rejected here, whose value may be replaced.
        rejected: Option<String>,
    },
    ApproveKey(String),
    SearchDevices,
    SetUp(Setup),
    Start(String),
}

/// The answers so far; `None` where the default still holds.
pub(super) struct Answers {
    names_profile: bool,
    step: Step,
    profile: String,
    pub key: KeyChoice,
    my_language: Option<String>,
    speech: Option<bool>,
    their_language: Option<String>,
    microphone: Option<String>,
    output: Option<String>,
    untranslated_voice: Option<bool>,
    saving: bool,
    error: Option<ApiError>,
    finish: Option<Finish>,
}

fn named(endpoints: &[Endpoint], name: Option<&str>) -> Option<String> {
    let found = endpoints.iter().find(|e| Some(e.name.as_str()) == name)?;
    Some(found.name.clone())
}

impl Answers {
    /// For profile `main`, or for another one whose name is asked first.
    pub fn new(names_profile: bool) -> Self {
        Self {
            names_profile,
            step: if names_profile { Step::Name } else { Step::Key },
            profile: if names_profile { "" } else { SETUP_PROFILE }.into(),
            key: KeyChoice::Checking,
            my_language: None,
            speech: None,
            their_language: None,
            microphone: None,
            output: None,
            untranslated_voice: None,
            saving: false,
            error: None,
            finish: None,
        }
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    /// The direction an earlier setup of this profile made for the user's speech.
    fn speak<'k>(&self, known: &'k Known) -> Option<&'k Direction> {
        let directions = &known.catalog.profile(&self.profile)?.directions;
        directions.iter().find(|d| d.id == SETUP_SPEAK_DIRECTION)
    }

    fn supported<'k>(&self, known: &'k Known) -> Option<&'k TargetLanguages> {
        let KeyChoice::Key { name, .. } = &self.key else {
            return None;
        };
        known.languages_of(name)
    }

    fn microphone(&self, known: &Known) -> Option<String> {
        let microphones = known.endpoints(EndpointKind::Source);
        named(&microphones, self.microphone.as_deref()).or_else(|| match microphones.as_slice() {
            [only] => Some(only.name.clone()),
            _ => None,
        })
    }

    fn output(&self, known: &Known) -> Option<String> {
        let outputs = known.endpoints(EndpointKind::Sink);
        let default = known
            .devices
            .as_ref()
            .and_then(|l| l.default_sink.as_deref());
        // An LT device is not among the outputs.
        named(&outputs, self.output.as_deref()).or_else(|| named(&outputs, default))
    }

    pub fn view(&self, known: &Known) -> Wizard {
        let supported = self.supported(known);
        let supports = |code: &str| supported.is_some_and(|s| s.supports(code));
        let speak = self.speak(known);
        let speech = self.speech.unwrap_or(speak.is_some_and(|d| d.enabled));
        let my_language = self
            .my_language
            .clone()
            .or_else(|| known.catalog.language.clone())
            .or_else(|| known.locale_language.clone().filter(|code| supports(code)));
        let their_language = self
            .their_language
            .clone()
            .unwrap_or_else(|| speak.map_or("en".into(), |d| d.target_language.clone()));
        // Settled by the languages step.
        let microphone = if self.step == Step::Languages {
            self.microphone(known)
        } else {
            self.microphone.clone()
        }
        .filter(|_| speech);
        let output = self.output(known);
        let name_taken =
            self.names_profile && self.finish.is_none() && known.catalog.has(&self.profile);
        let devices_known = known.devices.is_some() || known.audio_error.is_some();
        let can_continue = !self.saving
            && match self.step {
                Step::Name => !self.profile.is_empty() && !name_taken,
                Step::Key => matches!(
                    &self.key,
                    KeyChoice::Key { check, .. }
                        if matches!(check.verdict, KeyVerdict::Works | KeyVerdict::NotChecked(_))
                ),
                Step::Languages => {
                    let heard = microphone.is_some()
                        || devices_known && known.endpoints(EndpointKind::Source).is_empty();
                    my_language.as_deref().is_some_and(supports)
                        && (!speech || supports(&their_language) && heard)
                }
                Step::Output => output.is_some() && known.audio_error.is_none(),
                Step::Finish => false,
            };
        Wizard {
            step: self.step,
            can_continue,
            can_go_back: self.previous().is_some(),
            profile: self.profile.clone(),
            name_taken,
            key: self.key.clone(),
            tier: match &self.key {
                KeyChoice::Key { name, .. } => known.key(name).map(|k| k.tier),
                _ => None,
            },
            languages: supported.map_or_default(listed),
            my_language,
            speech,
            their_language,
            untranslated_voice: microphone.is_some().then(|| {
                self.untranslated_voice.unwrap_or_else(|| {
                    known
                        .device(SETUP_SPEAK_DEVICE)
                        .is_none_or(|s| s.device.passthrough.is_some())
                })
            }),
            microphone,
            output,
            audio_error: known.audio_error.clone(),
            searching: known.searching,
            saving: self.saving,
            stops_run: self.step == Step::Output && known.runs(),
            error: self.error.clone(),
            finish: self.finish.clone(),
        }
    }

    /// Takes `answer`; none is taken while the setup is being saved.
    pub fn answer(&mut self, answer: Answer, known: &Known) -> Option<Action> {
        if self.saving {
            return None;
        }
        match answer {
            Answer::Name(name) => name.trim().clone_into(&mut self.profile),
            Answer::StoredKey(name) => {
                self.key = KeyChoice::Checking;
                return Some(Action::CheckKey(name));
            }
            Answer::PastedKey { tier, value } => {
                let rejected = match std::mem::replace(&mut self.key, KeyChoice::Checking) {
                    KeyChoice::Key { name, check } => {
                        matches!(check.verdict, KeyVerdict::Rejected(_)).then_some(name)
                    }
                    KeyChoice::Checking | KeyChoice::None => None,
                };
                return Some(Action::PasteKey {
                    tier,
                    value,
                    rejected,
                });
            }
            Answer::ApproveKey => {
                let key = std::mem::replace(&mut self.key, KeyChoice::Checking);
                if let KeyChoice::Key { name, .. } = key {
                    return Some(Action::ApproveKey(name));
                }
                self.key = key;
            }
            Answer::MyLanguage(code) => self.my_language = Some(code),
            Answer::Speech(speech) => self.speech = Some(speech),
            Answer::TheirLanguage(code) => self.their_language = Some(code),
            Answer::Microphone(name) => self.microphone = Some(name),
            Answer::Output(name) => self.output = Some(name),
            Answer::UntranslatedVoice(on) => self.untranslated_voice = Some(on),
            Answer::SearchDevices => return Some(Action::SearchDevices),
            Answer::Next => return self.next(known),
            Answer::Back => self.step = self.previous().unwrap_or(self.step),
            Answer::Start => {
                if self.step == Step::Finish {
                    return Some(Action::Start(self.profile.clone()));
                }
            }
        }
        None
    }

    fn previous(&self) -> Option<Step> {
        match self.step {
            Step::Key if self.names_profile => Some(Step::Name),
            Step::Languages => Some(Step::Key),
            Step::Output => Some(Step::Languages),
            Step::Name | Step::Key | Step::Finish => None,
        }
    }

    fn next(&mut self, known: &Known) -> Option<Action> {
        let shown = self.view(known);
        if !shown.can_continue {
            return None;
        }
        match self.step {
            Step::Name => self.step = Step::Key,
            Step::Key => self.step = Step::Languages,
            Step::Languages => {
                self.microphone = shown.microphone;
                self.step = Step::Output;
            }
            Step::Output => {
                let KeyChoice::Key { name: key, .. } = shown.key else {
                    return None;
                };
                let setup = Setup {
                    profile: shown.profile,
                    key,
                    language: shown.my_language?,
                    output: shown.output?,
                    speech: shown.microphone.map(|microphone| Speech {
                        language: shown.their_language,
                        microphone,
                        passthrough: shown.untranslated_voice,
                    }),
                };
                self.saving = true;
                self.error = None;
                return Some(Action::SetUp(setup));
            }
            Step::Finish => {}
        }
        None
    }

    /// Takes the result of the setup; a failed one may be tried again.
    pub fn set_up(&mut self, result: Result<Finish, ApiError>) {
        self.saving = false;
        match result {
            Ok(finish) => {
                self.finish = Some(finish);
                self.step = Step::Finish;
            }
            Err(e) => self.error = Some(e),
        }
    }
}

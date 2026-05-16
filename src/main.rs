mod audio;
mod processing;
mod project;
mod results;

use std::{
    future::Future,
    path::{Path, PathBuf},
    thread,
};

use iced::{
    Element, Length, Subscription, Task, Theme, alignment, keyboard,
    widget::{
        Space, button, column, container, horizontal_rule, row, scrollable, text, text_input,
    },
};
use rand::Rng;
use rfd::FileDialog;
use serde::Serialize;

use crate::{
    audio::{AudioEngine, LoopInfo},
    processing::{CachedGroup, process_project},
    project::{AudioPair, BatchProject, load_project, save_project},
    results::{binomial_tail_probability, confidence_percent},
};

fn main() -> iced::Result {
    iced::application("ABX Batch", AbxApp::update, AbxApp::view)
        .subscription(AbxApp::subscription)
        .theme(AbxApp::theme)
        .run_with(AbxApp::new)
}

struct AbxApp {
    engine: Option<AudioEngine>,
    output_sample_rate: u32,
    current_view: ViewMode,
    quick: QuickForm,
    import_path: String,
    wizard: WizardState,
    session: Option<Session>,
    current_project_title: String,
    pending_project_title: String,
    result_json: String,
    result_save_path: String,
    active_slot: Option<Slot>,
    loop_enabled: bool,
    loop_seconds: String,
    loop_status: String,
    status: String,
    loading: bool,
}

impl AbxApp {
    fn new() -> (Self, Task<Message>) {
        let (engine, output_sample_rate, status) = match AudioEngine::new() {
            Ok(engine) => {
                let sample_rate = engine.sample_rate();
                (
                    Some(engine),
                    sample_rate,
                    format!("Audio device ready at {sample_rate} Hz"),
                )
            }
            Err(error) => (None, 48_000, format!("Audio output unavailable: {error}")),
        };

        (
            Self {
                engine,
                output_sample_rate,
                current_view: ViewMode::Quick,
                quick: QuickForm::default(),
                import_path: "examples/batch_project.example.json".to_owned(),
                wizard: WizardState::default(),
                session: None,
                current_project_title: String::new(),
                pending_project_title: String::new(),
                result_json: String::new(),
                result_save_path: "abx_results.json".to_owned(),
                active_slot: None,
                loop_enabled: false,
                loop_seconds: "10".to_owned(),
                loop_status: "Loop off".to_owned(),
                status,
                loading: false,
            },
            Task::none(),
        )
    }

    fn theme(&self) -> Theme {
        Theme::Dark
    }

    fn subscription(&self) -> Subscription<Message> {
        keyboard::on_key_press(handle_key_press)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ViewChanged(view) => {
                self.current_view = view;
                Task::none()
            }
            Message::QuickNameChanged(value) => {
                self.quick.name = value;
                Task::none()
            }
            Message::PickQuickA => self.pick_quick_audio(Slot::A),
            Message::PickQuickB => self.pick_quick_audio(Slot::B),
            Message::QuickTrialsChanged(value) => {
                self.quick.trials = value;
                Task::none()
            }
            Message::StartQuick => self.start_quick(),
            Message::PickBatchProject => self.pick_and_load_batch_project(),
            Message::LoadBatch => self.load_batch_project(),
            Message::WizardTitleChanged(value) => {
                self.wizard.title = value;
                Task::none()
            }
            Message::WizardGroupNameChanged(value) => {
                self.wizard.group_name = value;
                Task::none()
            }
            Message::PickWizardA => self.pick_wizard_audio(Slot::A),
            Message::PickWizardB => self.pick_wizard_audio(Slot::B),
            Message::WizardTrialsChanged(value) => {
                self.wizard.trials = value;
                Task::none()
            }
            Message::WizardAddGroup => {
                match self.wizard.add_current_group() {
                    Ok(()) => self.status = "Group added to project draft".to_owned(),
                    Err(error) => self.status = error,
                }
                Task::none()
            }
            Message::WizardRemoveGroup(index) => {
                if index < self.wizard.groups.len() {
                    self.wizard.groups.remove(index);
                    self.status = "Group removed from project draft".to_owned();
                }
                Task::none()
            }
            Message::WizardSaveProject => self.save_wizard_project(),
            Message::WizardSaved(result) => {
                match result {
                    Ok(()) => self.status = "Project JSON saved".to_owned(),
                    Err(error) => self.status = format!("Project save failed: {error}"),
                }
                Task::none()
            }
            Message::WizardStartProject => self.start_wizard_project(),
            Message::AudioLoaded(result) => {
                self.loading = false;
                self.active_slot = None;
                self.clear_loop_state();
                match result {
                    Ok(groups) => {
                        let title = self.pending_project_title.clone();
                        self.current_project_title = title.clone();
                        self.session = Some(Session::new(groups));
                        self.result_json.clear();
                        self.current_view = ViewMode::Quick;
                        self.status = format!("Loaded project: {title}");
                    }
                    Err(error) => {
                        self.session = None;
                        self.status = format!("Load failed: {error}");
                    }
                }
                Task::none()
            }
            Message::Play(slot) => {
                self.play_slot(slot, false);
                Task::none()
            }
            Message::Restart(slot) => {
                self.play_slot(slot, true);
                Task::none()
            }
            Message::Pause => {
                if let Some(engine) = &self.engine {
                    engine.pause();
                }
                self.active_slot = None;
                Task::none()
            }
            Message::ToggleLoop => {
                self.toggle_loop();
                Task::none()
            }
            Message::LoopSecondsChanged(value) => {
                self.loop_seconds = value;
                self.refresh_loop_window();
                Task::none()
            }
            Message::Answer(guess_is_a) => {
                self.answer_current_trial(guess_is_a);
                Task::none()
            }
            Message::SaveResults => self.save_results(),
            Message::ResultsSaved(result) => {
                match result {
                    Ok(()) => self.status = "Results JSON saved".to_owned(),
                    Err(error) => self.status = format!("Results save failed: {error}"),
                }
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let header = row![
            column![
                text("ABX Batch").size(30),
                text(format!("Output device: {} Hz", self.output_sample_rate)).size(13),
            ]
            .spacing(4)
            .width(Length::Fill),
            status_badge(&self.status),
        ]
        .align_y(alignment::Vertical::Center)
        .spacing(16);

        let workspace = row![
            container(self.view_active())
                .width(Length::FillPortion(3))
                .style(iced::widget::container::rounded_box),
            container(self.view_session())
                .width(Length::FillPortion(2))
                .style(iced::widget::container::rounded_box),
        ]
        .spacing(16);

        let body = column![header, self.view_tabs(), workspace]
            .spacing(16)
            .padding(24)
            .width(Length::Fill)
            .max_width(1180);

        container(scrollable(body))
            .center_x(Length::Fill)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_tabs(&self) -> Element<'_, Message> {
        row![
            tab_button("Quick Start", ViewMode::Quick, self.current_view),
            tab_button("Batch JSON", ViewMode::Batch, self.current_view),
            tab_button("Create Project", ViewMode::Wizard, self.current_view),
            tab_button("Results", ViewMode::Results, self.current_view),
        ]
        .spacing(8)
        .into()
    }

    fn view_active(&self) -> Element<'_, Message> {
        match self.current_view {
            ViewMode::Quick => self.view_quick(),
            ViewMode::Batch => self.view_batch(),
            ViewMode::Wizard => self.view_wizard(),
            ViewMode::Results => self.view_results(),
        }
    }

    fn view_quick(&self) -> Element<'_, Message> {
        let can_start =
            !self.loading && !self.quick.a_path.is_empty() && !self.quick.b_path.is_empty();

        column![
            section_header("Quick ABX", "Single pair"),
            labeled_input("Name", &self.quick.name, Message::QuickNameChanged),
            file_picker_row("A", &self.quick.a_path, Message::PickQuickA),
            file_picker_row("B", &self.quick.b_path, Message::PickQuickB),
            labeled_input("Trials", &self.quick.trials, Message::QuickTrialsChanged),
            row![
                Space::with_width(Length::Fill),
                button(text(if self.loading {
                    "Preparing..."
                } else {
                    "Start ABX"
                }))
                .padding([10, 18])
                .style(iced::widget::button::primary)
                .on_press_maybe(can_start.then_some(Message::StartQuick)),
            ]
            .align_y(alignment::Vertical::Center),
        ]
        .spacing(14)
        .padding(18)
        .into()
    }

    fn view_batch(&self) -> Element<'_, Message> {
        column![
            section_header("Batch JSON", "Multiple groups"),
            file_summary("Selected project", &self.import_path),
            row![
                button(text(if self.loading {
                    "Preparing..."
                } else {
                    "Open JSON"
                }))
                .padding([10, 18])
                .style(iced::widget::button::primary)
                .on_press_maybe((!self.loading).then_some(Message::PickBatchProject)),
                button(text("Load Selected"))
                    .padding([10, 18])
                    .style(iced::widget::button::secondary)
                    .on_press_maybe(
                        (!self.loading && !self.import_path.is_empty())
                            .then_some(Message::LoadBatch)
                    ),
            ]
            .spacing(10),
        ]
        .spacing(14)
        .padding(18)
        .into()
    }

    fn view_wizard(&self) -> Element<'_, Message> {
        let mut groups = column![text("Groups").size(18)].spacing(8);

        if self.wizard.groups.is_empty() {
            groups = groups.push(empty_state("No groups added"));
        } else {
            for (index, group) in self.wizard.groups.iter().enumerate() {
                let title = format!("{}. {}", index + 1, group.name);
                let detail = format!(
                    "A: {}   B: {}   trials: {}",
                    compact_path(&group.a.display().to_string()),
                    compact_path(&group.b.display().to_string()),
                    group.trials.unwrap_or(self.wizard.default_trials())
                );
                groups = groups.push(
                    container(
                        row![
                            column![text(title).size(15), text(detail).size(12)]
                                .spacing(4)
                                .width(Length::Fill),
                            button(text("Remove"))
                                .padding([8, 12])
                                .style(iced::widget::button::danger)
                                .on_press(Message::WizardRemoveGroup(index)),
                        ]
                        .align_y(alignment::Vertical::Center)
                        .spacing(10),
                    )
                    .padding(10)
                    .width(Length::Fill)
                    .style(iced::widget::container::bordered_box),
                );
            }
        }

        column![
            section_header("Create Project", "Project draft"),
            labeled_input("Title", &self.wizard.title, Message::WizardTitleChanged),
            horizontal_rule(1),
            labeled_input(
                "Group",
                &self.wizard.group_name,
                Message::WizardGroupNameChanged
            ),
            file_picker_row("A", &self.wizard.a_path, Message::PickWizardA),
            file_picker_row("B", &self.wizard.b_path, Message::PickWizardB),
            labeled_input("Trials", &self.wizard.trials, Message::WizardTrialsChanged),
            row![
                button(text("Add Group"))
                    .padding([10, 18])
                    .style(iced::widget::button::secondary)
                    .on_press(Message::WizardAddGroup),
                button(text("Start Draft"))
                    .padding([10, 18])
                    .style(iced::widget::button::primary)
                    .on_press_maybe(
                        (!self.loading && !self.wizard.groups.is_empty())
                            .then_some(Message::WizardStartProject)
                    ),
            ]
            .spacing(10),
            horizontal_rule(1),
            groups,
            horizontal_rule(1),
            file_summary("Last save target", &self.wizard.save_path),
            button(text("Save JSON"))
                .padding([10, 18])
                .style(iced::widget::button::secondary)
                .on_press(Message::WizardSaveProject),
        ]
        .spacing(14)
        .padding(18)
        .into()
    }

    fn view_results(&self) -> Element<'_, Message> {
        let content = if self.result_json.trim().is_empty() {
            "No completed results".to_owned()
        } else {
            self.result_json.clone()
        };

        column![
            section_header("Results", "ABX confidence"),
            file_summary("Last save target", &self.result_save_path),
            row![
                Space::with_width(Length::Fill),
                button(text("Save Results"))
                    .padding([10, 18])
                    .style(iced::widget::button::primary)
                    .on_press_maybe(
                        (!self.result_json.trim().is_empty()).then_some(Message::SaveResults)
                    ),
            ],
            container(scrollable(text(content).size(14)))
                .height(Length::Fixed(360.0))
                .width(Length::Fill)
                .padding(12)
                .style(iced::widget::container::bordered_box),
        ]
        .spacing(14)
        .padding(18)
        .into()
    }

    fn view_session(&self) -> Element<'_, Message> {
        let Some(session) = &self.session else {
            return column![
                section_header("Session", "Playback"),
                empty_state("No active session")
            ]
            .spacing(14)
            .padding(18)
            .into();
        };

        if session.finished {
            return column![
                section_header("Session", "Complete"),
                text("Session complete").size(18),
                button(text("View Results"))
                    .padding([10, 18])
                    .style(iced::widget::button::primary)
                    .on_press(Message::ViewChanged(ViewMode::Results)),
            ]
            .spacing(14)
            .padding(18)
            .into();
        }

        let Some(group) = session.current_group() else {
            return column![
                section_header("Session", "Playback"),
                empty_state("No active group")
            ]
            .spacing(14)
            .padding(18)
            .into();
        };

        let answered = group.answers.len();
        let correct = group.answers.iter().filter(|answer| answer.correct).count();
        let progress = format!(
            "Group {}/{} | Trial {}/{}",
            session.current_group + 1,
            session.groups.len(),
            answered + 1,
            group.cached.trials
        );
        let score = format!("Score: {correct}/{answered}");
        let report = &group.cached.report;
        let processing = format!(
            "align {:+.2} ms | gain A {:+.2} dB | gain B {:+.2} dB | {:.2} s cached",
            report.alignment_lag_ms, report.gain_a_db, report.gain_b_db, report.duration_seconds
        );
        let listening = self
            .active_slot
            .map(|slot| format!("Listening: {}", slot.label()))
            .unwrap_or_else(|| "Listening: -".to_owned());

        column![
            section_header("Session", "Playback"),
            text(&group.cached.name).size(22),
            row![
                text(progress).size(15),
                Space::with_width(Length::Fill),
                text(score).size(15),
            ]
            .align_y(alignment::Vertical::Center),
            text(processing).size(14),
            text(listening).size(14),
            row![
                text("Loop").width(Length::Fixed(54.0)),
                text_input("seconds", &self.loop_seconds)
                    .on_input(Message::LoopSecondsChanged)
                    .padding(8)
                    .width(Length::Fixed(82.0)),
                button(text(if self.loop_enabled { "On" } else { "Off" }))
                    .padding([9, 16])
                    .style(if self.loop_enabled {
                        iced::widget::button::primary
                    } else {
                        iced::widget::button::secondary
                    })
                    .on_press(Message::ToggleLoop),
                text(&self.loop_status).size(13).width(Length::Fill),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
            text("Keys: A/B/X switch playback, R toggles loop").size(12),
            row![
                playback_button("A", Slot::A, self.active_slot, Message::Play(Slot::A)),
                playback_button("B", Slot::B, self.active_slot, Message::Play(Slot::B)),
                playback_button("X", Slot::X, self.active_slot, Message::Play(Slot::X)),
            ]
            .spacing(10),
            row![
                button(text("Restart X"))
                    .padding([10, 18])
                    .style(iced::widget::button::secondary)
                    .on_press(Message::Restart(Slot::X)),
                button(text("Pause"))
                    .padding([10, 18])
                    .style(iced::widget::button::secondary)
                    .on_press(Message::Pause),
            ]
            .spacing(10),
            horizontal_rule(1),
            row![
                button(text("X is A"))
                    .padding([12, 20])
                    .style(iced::widget::button::success)
                    .on_press(Message::Answer(true)),
                button(text("X is B"))
                    .padding([12, 20])
                    .style(iced::widget::button::success)
                    .on_press(Message::Answer(false)),
            ]
            .spacing(10),
        ]
        .spacing(14)
        .padding(18)
        .into()
    }

    fn pick_quick_audio(&mut self, slot: Slot) -> Task<Message> {
        let Some(path) = pick_audio_file() else {
            return Task::none();
        };

        match slot {
            Slot::A => self.quick.a_path = path_to_string(path),
            Slot::B => self.quick.b_path = path_to_string(path),
            Slot::X => {}
        }

        Task::none()
    }

    fn pick_wizard_audio(&mut self, slot: Slot) -> Task<Message> {
        let Some(path) = pick_audio_file() else {
            return Task::none();
        };

        match slot {
            Slot::A => self.wizard.a_path = path_to_string(path),
            Slot::B => self.wizard.b_path = path_to_string(path),
            Slot::X => {}
        }

        Task::none()
    }

    fn pick_and_load_batch_project(&mut self) -> Task<Message> {
        let Some(path) = pick_project_file() else {
            return Task::none();
        };

        self.import_path = path_to_string(path);
        self.load_batch_project()
    }

    fn start_quick(&mut self) -> Task<Message> {
        let trials = match parse_trials(&self.quick.trials) {
            Ok(trials) => trials,
            Err(error) => {
                self.status = error;
                return Task::none();
            }
        };

        if self.quick.a_path.trim().is_empty() || self.quick.b_path.trim().is_empty() {
            self.status = "A path and B path are required".to_owned();
            return Task::none();
        }

        let title = "Quick ABX".to_owned();
        let group_name = if self.quick.name.trim().is_empty() {
            "Quick Pair".to_owned()
        } else {
            self.quick.name.clone()
        };
        let project = BatchProject {
            title,
            default_trials: trials,
            groups: vec![AudioPair {
                name: group_name,
                a: PathBuf::from(self.quick.a_path.trim()),
                b: PathBuf::from(self.quick.b_path.trim()),
                trials: Some(trials),
            }],
        };

        self.start_project(project)
    }

    fn load_batch_project(&mut self) -> Task<Message> {
        match load_project(self.import_path.trim()) {
            Ok(project) => self.start_project(project),
            Err(error) => {
                self.status = format!("Project load failed: {error}");
                Task::none()
            }
        }
    }

    fn save_wizard_project(&mut self) -> Task<Message> {
        let project = match self.wizard.build_project() {
            Ok(project) => project,
            Err(error) => {
                self.status = error;
                return Task::none();
            }
        };
        let Some(path) = save_project_file(&self.wizard.save_path) else {
            return Task::none();
        };
        self.wizard.save_path = path_to_string(path.clone());

        Task::perform(
            blocking_task(move || save_project(path, &project).map_err(|error| error.to_string())),
            Message::WizardSaved,
        )
    }

    fn start_wizard_project(&mut self) -> Task<Message> {
        match self.wizard.build_project() {
            Ok(project) => self.start_project(project),
            Err(error) => {
                self.status = error;
                Task::none()
            }
        }
    }

    fn start_project(&mut self, project: BatchProject) -> Task<Message> {
        if self.engine.is_none() {
            self.status = "Audio output is unavailable".to_owned();
            return Task::none();
        }

        self.pending_project_title = project.title.clone();
        self.active_slot = None;
        self.clear_loop_state();
        self.loading = true;
        self.status = format!("Decoding and caching project: {}", project.title);
        let sample_rate = self.output_sample_rate;

        Task::perform(
            blocking_task(move || {
                process_project(project, sample_rate).map_err(|error| error.to_string())
            }),
            Message::AudioLoaded,
        )
    }

    fn play_slot(&mut self, slot: Slot, restart: bool) {
        let Some(engine) = &self.engine else {
            self.status = "Audio output is unavailable".to_owned();
            return;
        };
        let Some(session) = &self.session else {
            self.status = "No active session".to_owned();
            return;
        };
        let Some(group) = session.current_group() else {
            self.status = "No active group".to_owned();
            return;
        };

        let buffer = match slot {
            Slot::A => &group.cached.a,
            Slot::B => &group.cached.b,
            Slot::X => {
                if group.x_is_a {
                    &group.cached.a
                } else {
                    &group.cached.b
                }
            }
        };

        if restart {
            engine.restart_and_play(buffer);
        } else {
            engine.play(buffer);
        }

        self.active_slot = Some(slot);
        self.status = format!("Playing {}", buffer.label);
    }

    fn toggle_loop(&mut self) {
        if self.loop_enabled {
            self.clear_loop_state();
            self.status = "Loop disabled".to_owned();
            return;
        }

        if self.active_slot.is_none() {
            self.status = "Play A, B, or X before enabling loop".to_owned();
            return;
        }

        let seconds = match self.parsed_loop_seconds() {
            Ok(seconds) => seconds,
            Err(error) => {
                self.status = error;
                return;
            }
        };

        let Some(engine) = &self.engine else {
            self.status = "Audio output is unavailable".to_owned();
            return;
        };

        match engine.set_loop_window(seconds) {
            Some(info) => {
                self.loop_enabled = true;
                self.loop_status = loop_info_text(info);
                self.status = format!("Loop enabled: {:.1}s", info.length_seconds);
            }
            None => self.status = "Start playback before enabling loop".to_owned(),
        }
    }

    fn refresh_loop_window(&mut self) {
        if !self.loop_enabled {
            return;
        }

        let seconds = match self.parsed_loop_seconds() {
            Ok(seconds) => seconds,
            Err(error) => {
                self.status = error;
                return;
            }
        };

        let Some(engine) = &self.engine else {
            return;
        };

        if let Some(info) = engine.set_loop_window(seconds) {
            self.loop_status = loop_info_text(info);
            self.status = format!("Loop window set to {:.1}s", info.length_seconds);
        }
    }

    fn clear_loop_state(&mut self) {
        if let Some(engine) = &self.engine {
            engine.clear_loop();
        }

        self.loop_enabled = false;
        self.loop_status = "Loop off".to_owned();
    }

    fn parsed_loop_seconds(&self) -> Result<f32, String> {
        let seconds = self
            .loop_seconds
            .trim()
            .parse::<f32>()
            .map_err(|_| "Loop seconds must be a positive number".to_owned())?;

        if !seconds.is_finite() || seconds <= 0.0 {
            Err("Loop seconds must be greater than zero".to_owned())
        } else {
            Ok(seconds.clamp(0.1, 600.0))
        }
    }

    fn answer_current_trial(&mut self, guess_is_a: bool) {
        if self.session.is_none() {
            self.status = "No active session".to_owned();
            return;
        }

        if let Some(engine) = &self.engine {
            engine.stop();
        }
        self.active_slot = None;
        self.clear_loop_state();

        let session = self.session.as_mut().expect("session checked above");
        if session.answer(guess_is_a) {
            self.result_json = session.to_result_json(&self.current_project_title);
            self.current_view = ViewMode::Results;
            self.status = "Session complete".to_owned();
        } else if let Some(group) = session.current_group() {
            self.status = format!(
                "Next trial: {} {}/{}",
                group.cached.name,
                group.answers.len() + 1,
                group.cached.trials
            );
        }
    }

    fn save_results(&mut self) -> Task<Message> {
        let raw = self.result_json.clone();

        if raw.trim().is_empty() {
            self.status = "No results to save".to_owned();
            return Task::none();
        }

        let Some(path) = save_results_file(&self.result_save_path) else {
            return Task::none();
        };
        self.result_save_path = path_to_string(path.clone());

        Task::perform(
            blocking_task(move || {
                std::fs::write(&path, raw)
                    .map_err(|error| format!("failed to write {}: {error}", path.display()))
            }),
            Message::ResultsSaved,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Quick,
    Batch,
    Wizard,
    Results,
}

#[derive(Debug, Clone)]
enum Message {
    ViewChanged(ViewMode),
    QuickNameChanged(String),
    PickQuickA,
    PickQuickB,
    QuickTrialsChanged(String),
    StartQuick,
    PickBatchProject,
    LoadBatch,
    WizardTitleChanged(String),
    WizardGroupNameChanged(String),
    PickWizardA,
    PickWizardB,
    WizardTrialsChanged(String),
    WizardAddGroup,
    WizardRemoveGroup(usize),
    WizardSaveProject,
    WizardSaved(Result<(), String>),
    WizardStartProject,
    AudioLoaded(Result<Vec<CachedGroup>, String>),
    Play(Slot),
    Restart(Slot),
    Pause,
    ToggleLoop,
    LoopSecondsChanged(String),
    Answer(bool),
    SaveResults,
    ResultsSaved(Result<(), String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    A,
    B,
    X,
}

impl Slot {
    fn label(self) -> &'static str {
        match self {
            Slot::A => "A",
            Slot::B => "B",
            Slot::X => "X",
        }
    }
}

#[derive(Clone)]
struct QuickForm {
    name: String,
    a_path: String,
    b_path: String,
    trials: String,
}

impl Default for QuickForm {
    fn default() -> Self {
        Self {
            name: "Quick Pair".to_owned(),
            a_path: String::new(),
            b_path: String::new(),
            trials: "8".to_owned(),
        }
    }
}

#[derive(Clone)]
struct WizardState {
    title: String,
    group_name: String,
    a_path: String,
    b_path: String,
    trials: String,
    save_path: String,
    groups: Vec<AudioPair>,
}

impl Default for WizardState {
    fn default() -> Self {
        Self {
            title: "Untitled ABX Project".to_owned(),
            group_name: "Group 1".to_owned(),
            a_path: String::new(),
            b_path: String::new(),
            trials: "8".to_owned(),
            save_path: "abx_project.json".to_owned(),
            groups: Vec::new(),
        }
    }
}

impl WizardState {
    fn default_trials(&self) -> usize {
        parse_trials(&self.trials).unwrap_or(8)
    }

    fn add_current_group(&mut self) -> Result<(), String> {
        let trials = parse_trials(&self.trials)?;

        if self.a_path.trim().is_empty() || self.b_path.trim().is_empty() {
            return Err("A path and B path are required".to_owned());
        }

        let name = if self.group_name.trim().is_empty() {
            format!("Group {}", self.groups.len() + 1)
        } else {
            self.group_name.trim().to_owned()
        };

        self.groups.push(AudioPair {
            name,
            a: PathBuf::from(self.a_path.trim()),
            b: PathBuf::from(self.b_path.trim()),
            trials: Some(trials),
        });
        self.group_name = format!("Group {}", self.groups.len() + 1);
        self.a_path.clear();
        self.b_path.clear();

        Ok(())
    }

    fn build_project(&self) -> Result<BatchProject, String> {
        let default_trials = parse_trials(&self.trials)?;
        let project = BatchProject {
            title: if self.title.trim().is_empty() {
                "Untitled ABX Project".to_owned()
            } else {
                self.title.trim().to_owned()
            },
            default_trials,
            groups: self.groups.clone(),
        };

        project.validate().map_err(|error| error.to_string())?;
        Ok(project)
    }
}

struct Session {
    groups: Vec<GroupSession>,
    current_group: usize,
    finished: bool,
}

impl Session {
    fn new(groups: Vec<CachedGroup>) -> Self {
        let mut rng = rand::thread_rng();

        Self {
            groups: groups
                .into_iter()
                .map(|cached| GroupSession {
                    cached,
                    answers: Vec::new(),
                    x_is_a: rng.gen_bool(0.5),
                })
                .collect(),
            current_group: 0,
            finished: false,
        }
    }

    fn current_group(&self) -> Option<&GroupSession> {
        self.groups.get(self.current_group)
    }

    fn current_group_mut(&mut self) -> Option<&mut GroupSession> {
        self.groups.get_mut(self.current_group)
    }

    fn answer(&mut self, guess_is_a: bool) -> bool {
        if self.finished {
            return true;
        }

        let mut rng = rand::thread_rng();
        let Some(group) = self.current_group_mut() else {
            self.finished = true;
            return true;
        };

        let trial = group.answers.len() + 1;
        let actual_is_a = group.x_is_a;
        let correct = guess_is_a == actual_is_a;
        group.answers.push(TrialRecord {
            trial,
            guessed: if guess_is_a { "A" } else { "B" }.to_owned(),
            actual: if actual_is_a { "A" } else { "B" }.to_owned(),
            correct,
        });

        if group.answers.len() < group.cached.trials {
            group.x_is_a = rng.gen_bool(0.5);
            return false;
        }

        if self.current_group + 1 < self.groups.len() {
            self.current_group += 1;
            return false;
        }

        self.finished = true;
        true
    }

    fn to_result_json(&self, title: &str) -> String {
        let groups = self
            .groups
            .iter()
            .map(|group| {
                let correct = group.answers.iter().filter(|answer| answer.correct).count();
                let total = group.answers.len();

                ExportGroup {
                    name: group.cached.name.clone(),
                    a_path: group.cached.a_path.display().to_string(),
                    b_path: group.cached.b_path.display().to_string(),
                    trials: total,
                    correct,
                    p_value: binomial_tail_probability(correct, total),
                    confidence_percent: confidence_percent(correct, total),
                    processing: group.cached.report.clone(),
                    answers: group.answers.clone(),
                }
            })
            .collect::<Vec<_>>();
        let total_trials = groups.iter().map(|group| group.trials).sum();
        let total_correct = groups.iter().map(|group| group.correct).sum();
        let export = ExportResults {
            title: title.to_owned(),
            total_trials,
            total_correct,
            p_value: binomial_tail_probability(total_correct, total_trials),
            confidence_percent: confidence_percent(total_correct, total_trials),
            groups,
        };

        serde_json::to_string_pretty(&export).unwrap_or_else(|error| {
            format!(
                "{{\"error\":\"failed to serialize results\",\"detail\":\"{}\"}}",
                error
            )
        })
    }
}

struct GroupSession {
    cached: CachedGroup,
    answers: Vec<TrialRecord>,
    x_is_a: bool,
}

#[derive(Debug, Clone, Serialize)]
struct TrialRecord {
    trial: usize,
    guessed: String,
    actual: String,
    correct: bool,
}

#[derive(Serialize)]
struct ExportResults {
    title: String,
    total_trials: usize,
    total_correct: usize,
    p_value: f64,
    confidence_percent: f64,
    groups: Vec<ExportGroup>,
}

#[derive(Serialize)]
struct ExportGroup {
    name: String,
    a_path: String,
    b_path: String,
    trials: usize,
    correct: usize,
    p_value: f64,
    confidence_percent: f64,
    processing: processing::ProcessingReport,
    answers: Vec<TrialRecord>,
}

fn tab_button(
    label: &'static str,
    view: ViewMode,
    current: ViewMode,
) -> iced::widget::Button<'static, Message> {
    let style = if view == current {
        iced::widget::button::primary
    } else {
        iced::widget::button::secondary
    };

    button(text(label))
        .padding([9, 14])
        .style(style)
        .on_press(Message::ViewChanged(view))
}

fn labeled_input<'a>(
    label: &'a str,
    value: &'a str,
    on_input: fn(String) -> Message,
) -> Element<'a, Message> {
    row![
        text(label).width(Length::Fixed(140.0)),
        text_input(label, value)
            .on_input(on_input)
            .padding(8)
            .width(Length::Fill),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center)
    .into()
}

fn section_header<'a>(title: &'a str, subtitle: &'a str) -> Element<'a, Message> {
    row![
        column![text(title).size(24), text(subtitle).size(13)].spacing(3),
        Space::with_width(Length::Fill),
    ]
    .align_y(alignment::Vertical::Center)
    .into()
}

fn status_badge<'a>(status: &'a str) -> Element<'a, Message> {
    container(text(status).size(13))
        .padding([8, 12])
        .style(iced::widget::container::bordered_box)
        .into()
}

fn empty_state<'a>(label: &'a str) -> Element<'a, Message> {
    container(text(label).size(14))
        .padding(14)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box)
        .into()
}

fn playback_button(
    label: &'static str,
    slot: Slot,
    active_slot: Option<Slot>,
    on_press: Message,
) -> iced::widget::Button<'static, Message> {
    let button = button(text(label)).padding([10, 22]).on_press(on_press);

    if active_slot == Some(slot) {
        button.style(iced::widget::button::primary)
    } else {
        button.style(iced::widget::button::secondary)
    }
}

fn handle_key_press(key: keyboard::Key, modifiers: keyboard::Modifiers) -> Option<Message> {
    if modifiers.command() || modifiers.control() || modifiers.alt() || modifiers.logo() {
        return None;
    }

    match key.as_ref() {
        keyboard::Key::Character(value) => match value.to_lowercase().as_str() {
            "a" => Some(Message::Play(Slot::A)),
            "b" => Some(Message::Play(Slot::B)),
            "x" => Some(Message::Play(Slot::X)),
            "r" => Some(Message::ToggleLoop),
            _ => None,
        },
        _ => None,
    }
}

fn loop_info_text(info: LoopInfo) -> String {
    format!(
        "{:.1}-{:.1}s ({:.1}s)",
        info.start_seconds, info.end_seconds, info.length_seconds
    )
}

fn file_picker_row<'a>(label: &'a str, path: &'a str, on_pick: Message) -> Element<'a, Message> {
    row![
        file_summary(label, path),
        button(text("Choose"))
            .padding([10, 16])
            .style(iced::widget::button::secondary)
            .on_press(on_pick),
    ]
    .spacing(10)
    .align_y(alignment::Vertical::Center)
    .into()
}

fn file_summary<'a>(label: &'a str, path: &'a str) -> Element<'a, Message> {
    let value = compact_path(path);
    let detail = if path.trim().is_empty() {
        "No file selected".to_owned()
    } else {
        shorten_middle(path, 74)
    };

    container(
        row![
            text(label).width(Length::Fixed(110.0)).size(14),
            column![text(value).size(14), text(detail).size(11)]
                .spacing(3)
                .width(Length::Fill),
        ]
        .align_y(alignment::Vertical::Center)
        .spacing(10),
    )
    .padding(10)
    .width(Length::Fill)
    .style(iced::widget::container::bordered_box)
    .into()
}

fn compact_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "No file selected".to_owned();
    }

    let path = Path::new(trimmed);
    let file = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(trimmed);
    let parent = path
        .parent()
        .and_then(|value| value.file_name())
        .and_then(|value| value.to_str());

    match parent {
        Some(parent) if !parent.is_empty() => format!("{parent}/{file}"),
        _ => file.to_owned(),
    }
}

fn shorten_middle(value: &str, max_chars: usize) -> String {
    let chars = value.chars().collect::<Vec<_>>();
    if chars.len() <= max_chars {
        return value.to_owned();
    }

    let keep = max_chars.saturating_sub(3);
    let left = keep / 2;
    let right = keep - left;
    let prefix = chars.iter().take(left).collect::<String>();
    let suffix = chars
        .iter()
        .skip(chars.len().saturating_sub(right))
        .collect::<String>();

    format!("{prefix}...{suffix}")
}

fn pick_audio_file() -> Option<PathBuf> {
    FileDialog::new()
        .set_title("Choose audio file")
        .add_filter(
            "Audio",
            &[
                "aac", "aif", "aiff", "caf", "flac", "m4a", "mp3", "ogg", "opus", "wav",
            ],
        )
        .pick_file()
}

fn pick_project_file() -> Option<PathBuf> {
    FileDialog::new()
        .set_title("Open ABX project")
        .add_filter("ABX project", &["json"])
        .pick_file()
}

fn save_project_file(previous: &str) -> Option<PathBuf> {
    FileDialog::new()
        .set_title("Save ABX project")
        .add_filter("ABX project", &["json"])
        .set_file_name(default_file_name(previous, "abx_project.json"))
        .save_file()
}

fn save_results_file(previous: &str) -> Option<PathBuf> {
    FileDialog::new()
        .set_title("Save ABX results")
        .add_filter("ABX results", &["json"])
        .set_file_name(default_file_name(previous, "abx_results.json"))
        .save_file()
}

fn default_file_name(path: &str, fallback: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

fn path_to_string(path: PathBuf) -> String {
    path.display().to_string()
}

fn parse_trials(value: &str) -> Result<usize, String> {
    let trials = value
        .trim()
        .parse::<usize>()
        .map_err(|_| "Trials must be a positive integer".to_owned())?;

    if trials == 0 {
        Err("Trials must be greater than zero".to_owned())
    } else {
        Ok(trials)
    }
}

fn blocking_task<T, F>(work: F) -> impl Future<Output = T> + Send + 'static
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (sender, receiver) = futures_channel::oneshot::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });

    async move { receiver.await.expect("background task canceled") }
}

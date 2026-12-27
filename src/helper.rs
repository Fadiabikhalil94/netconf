//! The administrator copy of the app. It carries out one command in a window
//! that shows each step, asks whether to keep the result, and undoes it when
//! the answer is no or never comes.

use std::cell::{Cell, RefCell};
use std::io;
use std::mem::zeroed;
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use netconf::settings::*;
use netconf::system::*;
use netconf::{State, adapters, to_wide};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::core::w;

use crate::dialog::{CANCEL, Dialog, Form, OK, show, tell};
use crate::look::{Painter, theme};

pub const FLAG: &str = "--apply";

/// How a command ended, as the exit code of the administrator copy.
pub const KEPT: u32 = 0;
pub const UNDONE: u32 = 1;
pub const FAILED: u32 = 2;
pub const UNCHANGED: u32 = 3;
/// The person said no to the Windows prompt, so there was no copy at all.
pub const REFUSED: u32 = 4;

/// Starts the administrator copy and waits until it ends. This blocks, also
/// while Windows asks for permission. `started` runs once it has that.
pub fn run_as_admin(owner: HWND, command: &Command, started: impl FnOnce()) -> io::Result<u32> {
    let program = std::env::current_exe()?;
    let program = to_wide(&program.to_string_lossy());
    let args: Vec<_> = command.to_args().iter().map(|a| quote(a)).collect();
    let args = to_wide(&format!("{FLAG} {}", args.join(" ")));
    unsafe {
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: owner,
            lpVerb: w!("runas"),
            lpFile: program.as_ptr(),
            lpParameters: args.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..zeroed()
        };
        if ShellExecuteExW(&mut info) == 0 {
            let error = io::Error::last_os_error();
            CoUninitialize();
            let refused = error.raw_os_error() == Some(ERROR_CANCELLED as i32);
            return if refused { Ok(REFUSED) } else { Err(error) };
        }
        CoUninitialize();
        started();
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = FAILED;
        GetExitCodeProcess(info.hProcess, &mut code);
        CloseHandle(info.hProcess);
        Ok(code)
    }
}

/// Carries out the command in `args`, and returns the exit code.
pub fn run(args: &[String]) -> u32 {
    let Some(command) = Command::from_args(args) else {
        tell(null_mut(), "Something went wrong", "The app received a command it doesn't know.");
        return FAILED;
    };
    let form = ProgressForm {
        heading: heading(&command),
        shared: Arc::default(),
        stage: Cell::new(Stage::Working),
        begun: Instant::now(),
        undo: RefCell::default(),
        code: Cell::new(FAILED),
    };
    form.work(move |report| carry_out(&command, report));
    show(null_mut(), &form);
    form.code.get()
}

fn heading(command: &Command) -> String {
    let (text, id) = match command {
        Command::TurnOn(id) => ("Turning on", id),
        Command::TurnOff(id) => ("Turning off", id),
        Command::Restart(id) => ("Restarting", id),
        Command::Gaming(id) => ("Applying gaming settings to", id),
        Command::Reset(id) => ("Resetting", id),
        Command::Set(id, _) => ("Changing", id),
        Command::Order(_) => return "Changing the adapter order".into(),
    };
    let all = adapters().unwrap_or_default();
    let name = all.iter().find(|a| a.id.eq_ignore_ascii_case(id)).map(|a| a.name.as_str());
    format!("{text} {}", name.unwrap_or("the adapter"))
}

/// What there is to show once the work is over.
enum Outcome {
    /// Nothing to ask or tell, so the window closes.
    Finished,
    /// The change is in place. Ask whether it may stay.
    Ask {
        text: String,
        undo: Undo,
    },
    Tell {
        heading: &'static str,
        text: String,
        code: u32,
    },
}

enum Undo {
    Settings(Vec<Target>),
    TurnOn(String),
}

type Report<'a> = &'a dyn Fn(String);

fn carry_out(command: &Command, report: Report) -> Result<Outcome, String> {
    match command {
        Command::TurnOn(id) => {
            report("Turning the adapter on".into());
            set_power(id, Power::On)?;
            wait_for(id, false);
            Ok(Outcome::Finished)
        }
        Command::Restart(id) => {
            let before = adapters().unwrap_or_default();
            let connected =
                before.iter().any(|a| a.id.eq_ignore_ascii_case(id) && a.state == State::Connected);
            report("Restarting the adapter".into());
            set_power(id, Power::Restart)?;
            sleep(Duration::from_secs(1));
            if connected {
                report("Waiting for the connection".into());
            }
            wait_for(id, connected);
            Ok(Outcome::Finished)
        }
        Command::TurnOff(id) => {
            report("Turning the adapter off".into());
            set_power(id, Power::Off)?;
            let text = "The adapter is turned off now.".into();
            Ok(Outcome::Ask { text, undo: Undo::TurnOn(id.clone()) })
        }
        _ => change_settings(command, report),
    }
}

fn take_back(undo: &Undo, report: Report) -> Result<Outcome, String> {
    report("Putting the old settings back".into());
    match undo {
        Undo::TurnOn(id) => {
            set_power(id, Power::On)?;
            wait_for(id, false);
        }
        Undo::Settings(all) => restore(all, report)?,
    }
    Ok(Outcome::Tell {
        heading: "Undone",
        text: "Your old settings are back.".into(),
        code: UNDONE,
    })
}

fn change_settings(command: &Command, report: Report) -> Result<Outcome, String> {
    report("Saving the current settings".into());
    let mut all: Vec<_> = adapters()
        .map_err(|e| format!("Could not read the adapters: {e}"))?
        .into_iter()
        .filter(is_on)
        .map(|a| {
            let settings = read_settings(&a);
            Target::new(a, settings)
        })
        .collect();
    change(command, &mut all)?;
    let mut text = describe(&all);
    if text.is_empty() {
        return Ok(Outcome::Tell {
            heading: "Nothing to change",
            text: "These settings are already in use.".into(),
            code: UNCHANGED,
        });
    }

    let gaming = match command {
        Command::Gaming(id) => all.iter().find(|t| t.adapter.id.eq_ignore_ascii_case(id)),
        _ => None,
    };
    let online = gaming.is_some_and(|t| route(&t.adapter).is_some());
    if online {
        report("Measuring the ping before the change".into());
    }
    let before = gaming.and_then(|t| ping(&t.adapter));

    let failure = all.iter().find_map(|t| turn_into(t, &t.to, report).err());
    if let Some(reason) = failure {
        report("That failed, so the old settings go back".into());
        let undone = match restore(&all, report) {
            Ok(()) => "Your old settings are back.".to_string(),
            Err(text) => text,
        };
        return Err(format!("Windows refused the change:\n{reason}\n\n{undone}"));
    }

    if let Some(target) = gaming {
        if before.is_some() {
            report("Measuring the ping after the change".into());
        }
        // First, because it helps most with the decision.
        text.insert(0, compare_ping(target, before) + "\n");
    }
    text.extend(check_mac(command));
    Ok(Outcome::Ask { text: text.join("\n"), undo: Undo::Settings(all) })
}

/// Changes the adapter from what it is now to `goal`.
fn turn_into(target: &Target, goal: &Settings, report: Report) -> Result<(), String> {
    let id = &target.adapter.id;
    let missing = || format!("{} did not come back.", target.adapter.name);
    let connected = target.adapter.state == State::Connected;
    let adapter = wait_for(id, false).ok_or_else(missing)?;
    let steps = plan(&read_settings(&adapter), goal, adapter.index);
    let name = &target.adapter.name;
    for (i, step) in steps.iter().enumerate() {
        if matches!(step, Step::Driver(_)) {
            report(format!("Changing the driver settings of {name} and restarting it"));
        } else if i == 0 || matches!(steps[i - 1], Step::Driver(_)) {
            report(format!("Changing the network settings of {name}"));
        }
        execute(step, id)?;
        if matches!(step, Step::Driver(_)) {
            // Give Windows time to notice that the adapter went away.
            sleep(Duration::from_secs(1));
            if connected {
                report(format!("Waiting for {name} to connect again"));
            }
            wait_for(id, connected).ok_or_else(missing)?;
        }
    }
    Ok(())
}

/// Puts every adapter back to how it was.
fn restore(all: &[Target], report: Report) -> Result<(), String> {
    let failed: Vec<_> = all
        .iter()
        .filter_map(|t| {
            // An adapter can be busy right after a change, so try twice.
            let result = turn_into(t, &t.from, report).or_else(|_| {
                sleep(Duration::from_secs(2));
                turn_into(t, &t.from, report)
            });
            result.err().map(|e| format!("{}: {e}", t.adapter.name))
        })
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Some old settings could not be put back:\n{}\n\nThe Reset button can repair this.",
        failed.join("\n")
    ))
}

fn compare_ping(target: &Target, before: Option<Ping>) -> String {
    let Some(before) = before else {
        return "Ping was not measured, because this adapter has no internet connection.".into();
    };
    // The connection needs a moment to settle after the restart.
    let after = wait_for(&target.adapter.id, true).and_then(|a| {
        sleep(Duration::from_secs(2));
        ping(&a)
    });
    let show = |p: Ping| {
        let Ping { average, worst, lost } = p;
        format!("{average:.1} ms on average, {worst:.1} at worst, {lost} of {PING_COUNT} lost")
    };
    match after {
        Some(after) => format!("Ping before: {}\nPing after: {}", show(before), show(after)),
        None => "There is no answer to a ping after the change. Undo is the safe choice.".into(),
    }
}

/// Some drivers accept a new MAC address and then ignore it.
fn check_mac(command: &Command) -> Option<String> {
    let Command::Set(id, edits) = command else {
        return None;
    };
    let wanted = edits.iter().find_map(|e| match e {
        Edit::Mac(Some(mac)) => Some(mac),
        _ => None,
    })?;
    let adapter = wait_for(id, false)?;
    (adapter.mac != wanted)
        .then(|| "\nThe driver ignored the new MAC address, so it still uses the old one.".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Working,
    /// Waiting for an answer until this moment.
    Asking(Instant),
    Told,
}

#[derive(Default)]
struct Shared {
    /// The last one is under way.
    steps: Vec<String>,
    outcome: Option<Result<Outcome, String>>,
}

struct ProgressForm {
    heading: String,
    shared: Arc<Mutex<Shared>>,
    stage: Cell<Stage>,
    begun: Instant,
    undo: RefCell<Option<Undo>>,
    code: Cell<u32>,
}

const HEADING: u16 = 10;
const BODY: u16 = 11;
const COUNTDOWN: u16 = 12;
const TIME_TO_ANSWER: Duration = Duration::from_secs(20);
/// Where the moving bar goes: left, top, right and bottom.
const BAR: [i32; 4] = [20, 288, 500, 292];

impl ProgressForm {
    /// Does the work beside the window, so that the window stays alive.
    fn work(&self, work: impl FnOnce(Report) -> Result<Outcome, String> + Send + 'static) {
        self.stage.set(Stage::Working);
        let shared = self.shared.clone();
        thread::spawn(move || {
            let result = work(&|step| shared.lock().unwrap().steps.push(step));
            shared.lock().unwrap().outcome = Some(result);
        });
    }

    fn finish(&self, d: &Dialog, outcome: Outcome) {
        match outcome {
            Outcome::Finished => {
                self.code.set(KEPT);
                d.close(true);
            }
            Outcome::Ask { text, undo } => {
                self.undo.replace(Some(undo));
                self.stage.set(Stage::Asking(Instant::now() + TIME_TO_ANSWER));
                d.set_text(HEADING, "Keep these changes?");
                d.set_area(BODY, &text);
                d.set_text(OK, "&Keep changes");
                d.set_text(CANCEL, "&Undo");
                for id in [BODY, COUNTDOWN, OK, CANCEL] {
                    d.reveal(id, true);
                }
                // A stray Enter should mean the safe choice.
                unsafe {
                    SetForegroundWindow(d.window);
                    SetFocus(d.item(CANCEL));
                }
            }
            Outcome::Tell { heading, text, code } => {
                self.code.set(code);
                self.stage.set(Stage::Told);
                d.set_text(HEADING, heading);
                d.set_area(BODY, &text);
                d.set_text(CANCEL, "Close");
                d.reveal(BODY, true);
                d.reveal(CANCEL, true);
                unsafe { SetFocus(d.item(CANCEL)) };
            }
        }
    }

    fn undo(&self, d: &Dialog) {
        let Some(undo) = self.undo.take() else {
            return;
        };
        self.shared.lock().unwrap().steps.clear();
        self.work(move |report| take_back(&undo, report));
        d.set_text(HEADING, "Undoing the change");
        for id in [BODY, COUNTDOWN, OK, CANCEL] {
            d.reveal(id, false);
        }
    }
}

impl Form for ProgressForm {
    fn shape(&self) -> (&str, i32, i32) {
        ("Network adapters", 520, 356)
    }

    fn init(&self, d: &Dialog) {
        d.heading(&self.heading, HEADING, [20, 16, 480, 30]);
        d.text_area("", BODY, [20, 56, 480, 224]);
        d.add(w!("STATIC"), "", 0, COUNTDOWN, [20, 314, 210, 22]);
        d.button("", CANCEL, [376, 308, 124, 32]);
        d.button("", OK, [240, 308, 128, 32]);
        for id in [BODY, COUNTDOWN, OK, CANCEL] {
            d.reveal(id, false);
        }
        d.tick(30);
        // Another window may be in front after the administrator prompt.
        unsafe {
            SetWindowPos(d.window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            SetForegroundWindow(d.window);
        }
    }

    fn command(&self, d: &Dialog, id: u16, _code: u32) {
        match (self.stage.get(), id) {
            (Stage::Asking(_), OK) => {
                self.code.set(KEPT);
                d.close(true);
            }
            // Closing the window counts as no answer.
            (Stage::Asking(_), CANCEL) => self.undo(d),
            (Stage::Told, OK | CANCEL) => d.close(false),
            // Stopping halfway would leave things half changed.
            _ => {}
        }
    }

    fn timer(&self, d: &Dialog) {
        let [left, top, right, bottom] = BAR.map(|v| d.scale(v));
        let mut moving = RECT { left, top, right, bottom };
        match self.stage.get() {
            Stage::Working => {
                // The steps are above the bar.
                moving.top = d.scale(56);
                let outcome = self.shared.lock().unwrap().outcome.take();
                if let Some(result) = outcome {
                    let outcome = result.unwrap_or_else(|text| Outcome::Tell {
                        heading: "That didn't work",
                        text,
                        code: FAILED,
                    });
                    self.finish(d, outcome);
                }
            }
            Stage::Asking(end) => {
                let left = end.saturating_duration_since(Instant::now());
                let text = format!("Undoing in {} seconds", left.as_millis().div_ceil(1000));
                if d.text(COUNTDOWN) != text {
                    d.set_text(COUNTDOWN, &text);
                }
                if left.is_zero() {
                    self.undo(d);
                }
            }
            Stage::Told => return,
        }
        unsafe { InvalidateRect(d.window, &moving, 0) };
    }

    fn paint(&self, _dialog: &Dialog, paint: &Painter) {
        let theme = theme();
        let [left, top, right, bottom] = BAR.map(|v| paint.scale(v));
        let bar = RECT { left, top, right, bottom };
        match self.stage.get() {
            Stage::Working => {
                let shared = self.shared.lock().unwrap();
                let row = paint.scale(28);
                let skip = shared.steps.len().saturating_sub(7);
                for (i, step) in shared.steps.iter().enumerate().skip(skip) {
                    let top = paint.scale(62) + (i - skip) as i32 * row;
                    let (x, y) = (paint.scale(30), top + row / 2);
                    let last = i + 1 == shared.steps.len();
                    if last {
                        paint.dot(x, y, 4, theme.accent);
                    } else {
                        paint.tick(x, y, theme.good);
                    }
                    let area = RECT { left: paint.scale(50), top, right, bottom: top + row };
                    let color = if last { theme.text } else { theme.dim };
                    paint.line(step, area, paint.fonts().normal, color, 0);
                }
                paint.busy_bar(&bar, self.begun.elapsed().as_millis());
            }
            Stage::Asking(end) => {
                // Shrinks as the time to answer runs out.
                let left = end.saturating_duration_since(Instant::now()).as_secs_f32();
                let part = left / TIME_TO_ANSWER.as_secs_f32();
                paint.fill(&bar, theme.border);
                let width = ((bar.right - bar.left) as f32 * part) as i32;
                paint.fill(&RECT { right: bar.left + width, ..bar }, theme.warn);
            }
            Stage::Told => {}
        }
    }
}

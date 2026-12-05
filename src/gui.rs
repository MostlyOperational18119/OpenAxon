//! Native macOS (AppKit) interface, built with objc2.
//!
//! All USB I/O happens on a worker thread that owns the adapter; it reports
//! back to the main thread through GCD. The worker also polls for the adapter
//! and servo being plugged in/out, like the original program's timer did.

use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use openaxon::ServoState;
use openaxon::config::*;
use openaxon::firmware::Firmware;
use openaxon::protocol::{AdapterInfo, Programmer, is_device_error};

// ------------------------------------------------------------------ worker

enum Job {
    Read,
    Write(Settings),
    Reset,
    Flash(Box<Firmware>, bool),
}

enum Event {
    Connected(AdapterInfo),
    Disconnected,
    ServoRead(Box<ServoState>),
    ServoRemoved,
    Busy(bool),
    Log(String),
    Error(String),
    Progress(Option<f64>),
}

fn post(ev: Event) {
    DispatchQueue::main().exec_async(move || {
        DELEGATE.with(|d| {
            if let Some(d) = d.get() {
                d.handle(ev);
            }
        })
    });
}

fn worker(rx: Receiver<Job>) {
    let mut prog: Option<Programmer> = None;
    // Whether a servo was present at the last poll.
    let mut servo_present = false;

    loop {
        let job = match rx.recv_timeout(Duration::from_millis(700)) {
            Ok(j) => Some(j),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };

        if prog.is_none() {
            match Programmer::open(false) {
                Ok(p) => {
                    post(Event::Connected(p.info.clone().unwrap()));
                    post(Event::Log("Adapter plugged in.".into()));
                    prog = Some(p);
                    servo_present = false;
                }
                Err(e) => {
                    if job.is_some() {
                        post(Event::Error(format!("{e:#}")));
                    }
                    continue;
                }
            }
        }
        let p = prog.as_mut().unwrap();

        let result: anyhow::Result<()> = match job {
            None => {
                // Idle poll: detect servo plug/unplug and auto-read on plug-in.
                match p.identify() {
                    Ok(_) if !servo_present => {
                        servo_present = true;
                        post(Event::Log("Servo plugged in.".into()));
                        p.read_servo().map(|s| post(Event::ServoRead(Box::new(s))))
                    }
                    Ok(_) => Ok(()),
                    Err(e) if is_device_error(&e) => Err(e),
                    Err(_) => {
                        if servo_present {
                            servo_present = false;
                            post(Event::ServoRemoved);
                            post(Event::Log("Servo removed.".into()));
                        }
                        Ok(())
                    }
                }
            }
            Some(job) => {
                post(Event::Busy(true));
                let r = run_job(p, job);
                post(Event::Busy(false));
                post(Event::Progress(None));
                if let Err(e) = &r {
                    if !is_device_error(e) {
                        post(Event::Error(format!("{e:#}")));
                    }
                }
                r
            }
        };

        if let Err(e) = result {
            if is_device_error(&e) {
                prog = None;
                post(Event::Disconnected);
                post(Event::Log(format!("Adapter removed ({e}).")));
            }
        }
    }
}

fn run_job(p: &mut Programmer, job: Job) -> anyhow::Result<()> {
    match job {
        Job::Read => {
            let s = p.read_servo()?;
            post(Event::ServoRead(Box::new(s)));
            post(Event::Log("Parameters read.".into()));
        }
        Job::Write(settings) => {
            p.write_settings(&settings)?;
            post(Event::Log("Parameters written.".into()));
            let s = p.read_servo()?;
            post(Event::ServoRead(Box::new(s)));
        }
        Job::Reset => {
            p.factory_reset()?;
            post(Event::Log("Factory defaults restored.".into()));
            let s = p.read_servo()?;
            post(Event::ServoRead(Box::new(s)));
        }
        Job::Flash(fw, force) => {
            post(Event::Progress(Some(0.0)));
            p.flash_firmware(
                &fw,
                force,
                &mut |m| post(Event::Log(m.to_string())),
                &mut |done, total| post(Event::Progress(Some(done as f64 / total as f64))),
            )?;
            post(Event::Log("Firmware update complete. Unplug and replug the servo.".into()));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ UI state

thread_local! {
    static DELEGATE: OnceCell<Retained<AppDelegate>> = const { OnceCell::new() };
}

#[derive(Default)]
struct State {
    adapter: Option<AdapterInfo>,
    servo: Option<ServoState>,
    /// Settings as currently edited in the UI.
    settings: Option<Settings>,
    /// Signal mode before the last popup change (for range rescaling).
    last_signal: Option<SignalMode>,
    busy: bool,
    log: String,
}

/// A slider with a value label next to it.
struct SliderRow {
    slider: Retained<NSSlider>,
    value: Retained<NSTextField>,
}

struct Ui {
    window: Retained<NSWindow>,
    info: Retained<NSTextField>,
    buttons: Vec<(Retained<NSButton>, ButtonKind)>,
    grid: Retained<NSGridView>,
    range: SliderRow,
    neutral: SliderRow,
    power: SliderRow,
    damping: SliderRow,
    sensitivity: Retained<NSPopUpButton>,
    signal: Retained<NSPopUpButton>,
    loss: Retained<NSPopUpButton>,
    inverted: Retained<NSButton>,
    soft_start: Retained<NSButton>,
    overload: Retained<NSButton>,
    stages: [(SliderRow, SliderRow); 3],
    pro_ptl: SliderRow,
    progress: Retained<NSProgressIndicator>,
    log: Retained<NSTextView>,
}

#[derive(Clone, Copy, PartialEq)]
enum ButtonKind {
    Read,
    Write,
    Open,
    Save,
    Defaults,
    Flash,
}

// Grid rows: range, neutral, power, damping, sensitivity, signal, loss,
// options, overload, stage 1–3, ProPTL.
const ROW_POWER: usize = 2;
const ROW_OPTIONS: usize = 7;
const ROW_PROPTL: usize = 12;
const ROW_COUNT: usize = 13;

pub struct Ivars {
    ui: OnceCell<Ui>,
    state: RefCell<State>,
    jobs: OnceCell<Sender<Job>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OpenAxonAppDelegate"]
    #[ivars = Ivars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _n: &NSNotification) {
            self.build_ui();
            let (tx, rx) = mpsc::channel();
            let _ = self.ivars().jobs.set(tx);
            std::thread::spawn(move || worker(rx));
            self.log("Waiting for the programming adapter…");
            if std::env::var_os("OPENAXON_DEMO").is_some() {
                self.handle(Event::ServoRead(Box::new(demo_servo())));
            }
            self.refresh();
            let app = NSApplication::sharedApplication(self.mtm());
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _app: &NSApplication) -> bool {
            true
        }
    }

    impl AppDelegate {
        #[unsafe(method(read:))]
        fn read_clicked(&self, _sender: Option<&AnyObject>) {
            self.send(Job::Read);
        }

        #[unsafe(method(write:))]
        fn write_clicked(&self, _sender: Option<&AnyObject>) {
            let s = self.ivars().state.borrow().settings.clone();
            if let Some(s) = s {
                self.send(Job::Write(s));
            }
        }

        #[unsafe(method(open:))]
        fn open_clicked(&self, _sender: Option<&AnyObject>) {
            self.open_svo();
        }

        #[unsafe(method(save:))]
        fn save_clicked(&self, _sender: Option<&AnyObject>) {
            self.save_svo();
        }

        #[unsafe(method(defaults:))]
        fn defaults_clicked(&self, _sender: Option<&AnyObject>) {
            if self.confirm(
                "Restore factory defaults?",
                "All settings on the connected servo will be reset.",
                "Restore",
            ) {
                self.send(Job::Reset);
            }
        }

        #[unsafe(method(flash:))]
        fn flash_clicked(&self, _sender: Option<&AnyObject>) {
            self.flash();
        }

        #[unsafe(method(controlChanged:))]
        fn control_changed(&self, _sender: Option<&AnyObject>) {
            self.controls_to_settings();
            self.refresh();
        }

        #[unsafe(method(signalChanged:))]
        fn signal_changed(&self, _sender: Option<&AnyObject>) {
            let ui = self.ui();
            let new = signal_from_index(ui.signal.indexOfSelectedItem());
            let old = self.ivars().state.borrow().last_signal;
            if let Some(old) = old {
                let r = SignalMode::rescale_range(old, new, ui.range.slider.intValue() as u8);
                ui.range.slider.setIntValue(r as i32);
            }
            self.controls_to_settings();
            self.refresh();
        }
    }
);

impl AppDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            ui: OnceCell::new(),
            state: RefCell::new(State::default()),
            jobs: OnceCell::new(),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn ui(&self) -> &Ui {
        self.ivars().ui.get().expect("UI not built")
    }

    fn send(&self, job: Job) {
        if let Some(tx) = self.ivars().jobs.get() {
            let _ = tx.send(job);
        }
    }

    fn log(&self, msg: &str) {
        let mut st = self.ivars().state.borrow_mut();
        st.log.push_str(msg);
        st.log.push('\n');
        if let Some(ui) = self.ivars().ui.get() {
            ui.log.setString(&NSString::from_str(st.log.trim_end()));
            unsafe { ui.log.scrollToEndOfDocument(None) };
        }
    }

    fn handle(&self, ev: Event) {
        match ev {
            Event::Connected(info) => self.ivars().state.borrow_mut().adapter = Some(info),
            Event::Disconnected => {
                let mut st = self.ivars().state.borrow_mut();
                st.adapter = None;
                st.servo = None;
            }
            Event::ServoRemoved => self.ivars().state.borrow_mut().servo = None,
            Event::ServoRead(s) => {
                {
                    let mut st = self.ivars().state.borrow_mut();
                    st.settings = s.settings.clone();
                    st.servo = Some(*s);
                }
                self.settings_to_controls();
            }
            Event::Busy(b) => self.ivars().state.borrow_mut().busy = b,
            Event::Log(m) => self.log(&m),
            Event::Error(m) => {
                self.log(&format!("Error: {m}"));
                self.alert("Something went wrong", &m);
            }
            Event::Progress(p) => {
                let ui = self.ui();
                match p {
                    Some(v) => {
                        ui.progress.setHidden(false);
                        ui.progress.setDoubleValue(v * 100.0);
                    }
                    None => ui.progress.setHidden(true),
                }
            }
        }
        self.refresh();
    }

    // ------------------------------------------------------------ actions

    fn open_svo(&self) {
        let mtm = self.mtm();
        let panel = NSOpenPanel::openPanel(mtm);
        set_file_types(&panel, "svo");
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(path) = panel_path(&panel) else { return };
        let kind = {
            let st = self.ivars().state.borrow();
            st.servo.as_ref().map(|s| s.kind).unwrap_or(ServoKind::Aas)
        };
        match ConfigBlock::load_svo(&path).map(|b| Settings::decode(kind, &b)) {
            Ok(Some(s)) => {
                self.ivars().state.borrow_mut().settings = Some(s);
                self.settings_to_controls();
                self.log(&format!("Loaded {} — press Write to apply it to the servo.", path.display()));
            }
            Ok(None) => self.alert("Can't open file", "This servo type has no editable settings."),
            Err(e) => self.alert("Can't open file", &format!("{e:#}")),
        }
        self.refresh();
    }

    fn save_svo(&self) {
        let (block, name) = {
            let st = self.ivars().state.borrow();
            let Some(servo) = &st.servo else { return };
            let mut block = servo.config.clone();
            if let Some(s) = &st.settings {
                s.apply(&mut block);
            }
            (block, servo.config.name().replace(' ', "_"))
        };
        let panel = NSSavePanel::savePanel(self.mtm());
        set_file_types(&panel, "svo");
        panel.setNameFieldStringValue(&NSString::from_str(&format!("{name}.svo")));
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(path) = panel_path(&panel) else { return };
        match block.save_svo(&path) {
            Ok(()) => self.log(&format!("Saved {}", path.display())),
            Err(e) => self.alert("Can't save file", &format!("{e:#}")),
        }
    }

    fn flash(&self) {
        let panel = NSOpenPanel::openPanel(self.mtm());
        set_file_types(&panel, "sfw");
        if panel.runModal() != NSModalResponseOK {
            return;
        }
        let Some(path) = panel_path(&panel) else { return };
        let fw = match Firmware::load(&path) {
            Ok(fw) => fw,
            Err(e) => return self.alert("Not a valid firmware file", &format!("{e:#}")),
        };
        let servo_name = {
            let st = self.ivars().state.borrow();
            st.servo.as_ref().map(|s| s.config.name())
        };
        let known = servo_name.as_ref().is_some_and(|n| n.replace(' ', "").len() >= 2);
        if known && servo_name.as_ref().unwrap().replace(' ', "") != fw.name {
            return self.alert(
                "Wrong firmware",
                &format!(
                    "This firmware is for \"{}\", but the connected servo is \"{}\".",
                    fw.name,
                    servo_name.unwrap().trim()
                ),
            );
        }
        let (title, text) = if known {
            (
                "Update servo firmware?".to_string(),
                format!(
                    "\"{}\" will be flashed onto the connected servo. Don't unplug anything until it finishes.",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            )
        } else {
            (
                "Unable to determine the servo model".to_string(),
                format!(
                    "This firmware is for \"{}\". Flashing firmware meant for a different servo may damage it. Continue anyway?",
                    fw.name
                ),
            )
        };
        if self.confirm(&title, &text, "Flash") {
            self.send(Job::Flash(Box::new(fw), !known));
        }
    }

    fn alert(&self, title: &str, text: &str) {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        alert.runModal();
    }

    fn confirm(&self, title: &str, text: &str, ok: &str) -> bool {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        alert.addButtonWithTitle(&NSString::from_str(ok));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.runModal() == NSAlertFirstButtonReturn
    }

    // ------------------------------------------------------------ sync

    fn settings_to_controls(&self) {
        let ui = self.ui();
        let mut st = self.ivars().state.borrow_mut();
        match &st.settings {
            Some(Settings::Aas(s)) => {
                ui.range.slider.setIntValue(s.range as i32);
                ui.neutral.slider.setIntValue(s.neutral as i32);
                ui.power.slider.setIntValue(s.power as i32);
                ui.damping.slider.setIntValue(s.damping as i32);
                ui.sensitivity.selectItemAtIndex(s.sensitivity as isize);
                ui.signal.selectItemAtIndex(signal_index(s.signal));
                ui.loss.selectItemAtIndex(s.loss as isize);
                set_checked(&ui.inverted, s.inverted);
                set_checked(&ui.soft_start, s.soft_start);
                set_checked(&ui.overload, s.overload_protection);
                for (row, l) in ui.stages.iter().zip(&s.overload_levels) {
                    row.0.slider.setIntValue(l.power as i32);
                    row.1.slider.setIntValue(l.time as i32);
                }
                st.last_signal = Some(s.signal);
            }
            Some(Settings::Upl(s)) => {
                set_checked(&ui.inverted, s.inverted);
                ui.power.slider.setIntValue(s.power as i32);
                ui.pro_ptl.slider.setIntValue(s.pro_ptl as i32);
            }
            None => {}
        }
    }

    fn controls_to_settings(&self) {
        let ui = self.ui();
        let mut st = self.ivars().state.borrow_mut();
        let v = |r: &SliderRow| r.slider.intValue();
        match &mut st.settings {
            Some(Settings::Aas(s)) => {
                s.range = v(&ui.range) as u8;
                s.neutral = v(&ui.neutral) as i16;
                s.power = v(&ui.power) as u8;
                s.damping = v(&ui.damping) as u16;
                s.sensitivity = Sensitivity::ALL[ui.sensitivity.indexOfSelectedItem().clamp(0, 3) as usize];
                s.signal = signal_from_index(ui.signal.indexOfSelectedItem());
                s.loss = LossBehavior::ALL[ui.loss.indexOfSelectedItem().clamp(0, 2) as usize];
                s.inverted = checked(&ui.inverted);
                s.soft_start = checked(&ui.soft_start);
                s.overload_protection = checked(&ui.overload);
                for (l, row) in s.overload_levels.iter_mut().zip(&ui.stages) {
                    l.power = v(&row.0) as u8;
                    l.time = v(&row.1) as u8;
                }
                let sig = s.signal;
                st.last_signal = Some(sig);
            }
            Some(Settings::Upl(s)) => {
                s.inverted = checked(&ui.inverted);
                s.power = v(&ui.power) as u8;
                s.pro_ptl = v(&ui.pro_ptl) as u8;
            }
            None => {}
        }
    }

    /// Update labels, visibility and enabled state from the current state.
    fn refresh(&self) {
        let Some(ui) = self.ivars().ui.get() else { return };
        let st = self.ivars().state.borrow();

        let mut info = match &st.adapter {
            Some(a) => format!("Adapter: connected ({})", a.product.trim()),
            None => "Adapter: not connected — plug in the Axon programmer".into(),
        };
        match &st.servo {
            Some(s) => {
                let (y, m, d) = s.config.production_date();
                info.push_str(&format!(
                    "\nServo: {} — {} · firmware {} · made {y}/{m}/{d}",
                    s.config.name().trim(),
                    s.kind.label(),
                    s.identity.firmware_version()
                ));
            }
            None if st.adapter.is_some() => info.push_str("\nServo: none detected"),
            None => {}
        }
        ui.info.setStringValue(&NSString::from_str(&info));

        let connected = st.adapter.is_some() && !st.busy;
        let has_servo = connected && st.servo.is_some();
        let has_settings = st.settings.is_some();
        let can_reset = st.servo.as_ref().is_some_and(|s| s.config.supports_factory_reset());
        for (b, kind) in &ui.buttons {
            b.setEnabled(match kind {
                ButtonKind::Read => connected,
                ButtonKind::Write => has_servo && has_settings,
                ButtonKind::Open => !st.busy,
                ButtonKind::Save => st.servo.is_some() && !st.busy,
                ButtonKind::Defaults => has_servo && can_reset,
                ButtonKind::Flash => connected,
            });
        }

        // Row visibility per servo family.
        let visible: &[usize] = match &st.settings {
            Some(Settings::Aas(_)) => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            Some(Settings::Upl(_)) => &[ROW_POWER, ROW_OPTIONS, ROW_PROPTL],
            None => &[],
        };
        for i in 0..ROW_COUNT {
            ui.grid.rowAtIndex(i as isize).setHidden(!visible.contains(&i));
        }
        ui.grid.setHidden(visible.is_empty());
        ui.soft_start.setHidden(matches!(st.settings, Some(Settings::Upl(_))));

        let ol = checked(&ui.overload);
        for (p, t) in &ui.stages {
            p.slider.setEnabled(ol);
            t.slider.setEnabled(ol);
        }

        let set = |r: &SliderRow, s: String| r.value.setStringValue(&NSString::from_str(&s));
        let iv = |r: &SliderRow| r.slider.intValue();
        set(&ui.range, iv(&ui.range).to_string());
        set(&ui.neutral, format!("{:+}", iv(&ui.neutral)));
        set(&ui.power, format!("{:.1} %", iv(&ui.power) as f64 * 100.0 / 255.0));
        set(&ui.damping, iv(&ui.damping).to_string());
        set(&ui.pro_ptl, format!("{:.1} s", iv(&ui.pro_ptl) as f64 * 0.1));
        for (p, t) in &ui.stages {
            set(p, format!("{:.1} %", iv(p) as f64 * 100.0 / 255.0));
            set(t, format!("{:.1} s", iv(t) as f64 * 0.102));
        }

        // Shrink/grow the window to fit, keeping its top edge in place.
        if let Some(content) = ui.window.contentView() {
            content.layoutSubtreeIfNeeded();
            let size = content.fittingSize();
            let old = ui.window.frame();
            let mut frame = ui.window.frameRectForContentRect(NSRect::new(NSPoint::ZERO, size));
            frame.origin.x = old.origin.x;
            frame.origin.y = old.origin.y + old.size.height - frame.size.height;
            if frame.size != old.size {
                ui.window.setFrame_display(frame, true);
            }
        }
    }

    // ------------------------------------------------------------ layout

    fn build_ui(&self) {
        let mtm = self.mtm();
        let target: &AnyObject = self.as_ref();

        let button = |title: &str, action: Sel| unsafe {
            NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(action), mtm)
        };
        let checkbox = |title: &str| unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str(title),
                Some(target),
                Some(sel!(controlChanged:)),
                mtm,
            )
        };
        let slider = |min: f64, max: f64, width: f64| {
            let s = unsafe {
                NSSlider::sliderWithValue_minValue_maxValue_target_action(
                    min, min, max, Some(target), Some(sel!(controlChanged:)), mtm,
                )
            };
            s.setContinuous(true);
            s.widthAnchor().constraintEqualToConstant(width).setActive(true);
            let value = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            value.widthAnchor().constraintEqualToConstant(70.0).setActive(true);
            value.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(0.0, unsafe { NSFontWeightRegular })));
            SliderRow { slider: s, value }
        };
        let popup = |items: &[String], action: Sel| {
            let p = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), NSRect::ZERO, false);
            for i in items {
                p.addItemWithTitle(&NSString::from_str(i));
            }
            unsafe {
                p.setTarget(Some(target));
                p.setAction(Some(action));
            }
            p
        };

        // Buttons.
        let buttons = vec![
            (button("Read", sel!(read:)), ButtonKind::Read),
            (button("Write", sel!(write:)), ButtonKind::Write),
            (button("Open…", sel!(open:)), ButtonKind::Open),
            (button("Save…", sel!(save:)), ButtonKind::Save),
            (button("Defaults", sel!(defaults:)), ButtonKind::Defaults),
            (button("Flash Firmware…", sel!(flash:)), ButtonKind::Flash),
        ];
        let button_views: Vec<&NSView> = buttons.iter().map(|(b, _)| view(&**b)).collect();
        let button_row = hstack(&button_views, mtm);

        // Settings controls.
        let range = slider(1.0, 255.0, 280.0);
        let neutral = slider(-127.0, 127.0, 280.0);
        let power = slider(100.0, 255.0, 280.0);
        let damping = slider(50.0, 600.0, 280.0);
        let pro_ptl = slider(0.0, 255.0, 280.0);
        let labels = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let sensitivity = popup(
            &Sensitivity::ALL.iter().map(|s| s.label().to_string()).collect::<Vec<_>>(),
            sel!(controlChanged:),
        );
        let signal = popup(
            &labels(&[
                "Standard, 500–2500 µs",
                "Standard, 900–2100 µs",
                "Standard, 1100–1900 µs",
                "Narrow band, 450–1050 µs",
                "Sanwa SSR, 130–470 µs",
            ]),
            sel!(signalChanged:),
        );
        let loss = popup(
            &LossBehavior::ALL.iter().map(|s| s.label().to_string()).collect::<Vec<_>>(),
            sel!(controlChanged:),
        );
        let inverted = checkbox("Inverted");
        let soft_start = checkbox("Soft start");
        let overload = checkbox("Overload protection");
        let stages = [0, 1, 2].map(|_| {
            let p = slider(OverloadLevel::POWER_MIN as f64, 255.0, 110.0);
            let t = slider(0.0, OverloadLevel::TIME_MAX as f64, 110.0);
            (p, t)
        });

        let label = |s: &str| {
            let l = NSTextField::labelWithString(&NSString::from_str(s), mtm);
            l
        };
        let srow = |r: &SliderRow| hstack(&[view(&*r.slider), view(&*r.value)], mtm);

        let mut rows: Vec<Retained<NSArray<NSView>>> = Vec::new();
        let mut add = |name: &str, content: Retained<NSView>| {
            let l = label(name);
            rows.push(NSArray::from_slice(&[view(&*l), &*content]));
        };
        add("Range:", srow(&range));
        add("Neutral:", srow(&neutral));
        add("Max power:", srow(&power));
        add("Damping:", srow(&damping));
        add("Sensitivity:", into_view(sensitivity.clone()));
        add("Signal:", into_view(signal.clone()));
        add("On signal loss:", into_view(loss.clone()));
        add("Options:", hstack(&[view(&*inverted), view(&*soft_start)], mtm));
        add("", into_view(overload.clone()));
        for (i, (p, t)) in stages.iter().enumerate() {
            let pl = label("power");
            let tl = label("after");
            add(
                &format!("Stage {}:", i + 1),
                hstack(&[view(&*pl), view(&*p.slider), view(&*p.value), view(&*tl), view(&*t.slider), view(&*t.value)], mtm),
            );
        }
        add("ProPTL:", srow(&pro_ptl));
        let grid = NSGridView::gridViewWithViews(&NSArray::from_retained_slice(&rows), mtm);
        grid.columnAtIndex(0).setXPlacement(NSGridCellPlacement::Trailing);
        grid.setRowSpacing(8.0);
        grid.setColumnSpacing(10.0);
        for i in 0..ROW_COUNT {
            grid.rowAtIndex(i as isize).setYPlacement(NSGridCellPlacement::Center);
        }

        // Info, progress, log.
        let info = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        info.setSelectable(true);
        let progress = NSProgressIndicator::new(mtm);
        progress.setIndeterminate(false);
        progress.setMinValue(0.0);
        progress.setMaxValue(100.0);
        progress.setHidden(true);
        progress.widthAnchor().constraintEqualToConstant(440.0).setActive(true);

        let scroll = NSTextView::scrollableTextView(mtm);
        let log: Retained<NSTextView> = scroll.documentView().unwrap().downcast().unwrap();
        log.setEditable(false);
        log.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(11.0, unsafe { NSFontWeightRegular })));
        scroll.heightAnchor().constraintEqualToConstant(120.0).setActive(true);
        scroll.setBorderType(NSBorderType::BezelBorder);

        let root = vstack(
            &[view(&*info), &*button_row, view(&*grid), view(&*progress), view(&*scroll)],
            mtm,
        );
        root.setEdgeInsets(NSEdgeInsets { top: 16.0, left: 20.0, bottom: 20.0, right: 20.0 });
        root.setSpacing(14.0);
        scroll
            .widthAnchor()
            .constraintEqualToAnchor_constant(&root.widthAnchor(), -40.0)
            .setActive(true);

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(640.0, 600.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("OpenAxon — Servo Programmer"));
        window.setContentView(Some(&root));
        window.center();
        window.makeKeyAndOrderFront(None);

        let ui = Ui {
            window,
            info,
            buttons,
            grid,
            range,
            neutral,
            power,
            damping,
            sensitivity,
            signal,
            loss,
            inverted,
            soft_start,
            overload,
            stages,
            pro_ptl,
            progress,
            log,
        };
        let _ = &ui.window;
        let _ = self.ivars().ui.set(ui);
    }
}

// ------------------------------------------------------------------ helpers

fn view<T: AsRef<NSView>>(v: &T) -> &NSView {
    v.as_ref()
}

fn into_view<T: objc2::Message + AsRef<NSView>>(v: Retained<T>) -> Retained<NSView> {
    // SAFETY: T is an NSView subclass.
    unsafe { Retained::cast_unchecked(v) }
}

fn stack(views: &[&NSView], orientation: NSUserInterfaceLayoutOrientation, mtm: MainThreadMarker) -> Retained<NSStackView> {
    let s = NSStackView::stackViewWithViews(&NSArray::from_slice(views), mtm);
    s.setOrientation(orientation);
    s.setAlignment(if orientation == NSUserInterfaceLayoutOrientation::Horizontal {
        NSLayoutAttribute::CenterY
    } else {
        NSLayoutAttribute::Leading
    });
    s
}

fn hstack(views: &[&NSView], mtm: MainThreadMarker) -> Retained<NSView> {
    into_view(stack(views, NSUserInterfaceLayoutOrientation::Horizontal, mtm))
}

fn vstack(views: &[&NSView], mtm: MainThreadMarker) -> Retained<NSStackView> {
    stack(views, NSUserInterfaceLayoutOrientation::Vertical, mtm)
}

fn checked(b: &NSButton) -> bool {
    b.state() == NSControlStateValueOn
}

fn set_checked(b: &NSButton, on: bool) {
    b.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
}

fn signal_index(s: SignalMode) -> isize {
    match s {
        SignalMode::Standard(PulseRange::Us500To2500) => 0,
        SignalMode::Standard(PulseRange::Us900To2100) => 1,
        SignalMode::Standard(PulseRange::Us1100To1900) => 2,
        SignalMode::NarrowBand => 3,
        SignalMode::SanwaSsr => 4,
    }
}

fn signal_from_index(i: isize) -> SignalMode {
    match i {
        1 => SignalMode::Standard(PulseRange::Us900To2100),
        2 => SignalMode::Standard(PulseRange::Us1100To1900),
        3 => SignalMode::NarrowBand,
        4 => SignalMode::SanwaSsr,
        _ => SignalMode::Standard(PulseRange::Us500To2500),
    }
}

fn set_file_types(panel: &NSSavePanel, ext: &str) {
    let types = NSArray::from_retained_slice(&[NSString::from_str(ext)]);
    #[allow(deprecated)]
    panel.setAllowedFileTypes(Some(&types));
}

fn panel_path(panel: &NSSavePanel) -> Option<PathBuf> {
    let url = panel.URL()?;
    Some(PathBuf::from(url.path()?.to_string()))
}

/// Sample servo for previewing the UI without hardware (`OPENAXON_DEMO=1`).
fn demo_servo() -> ServoState {
    let mut b = [0u8; CONFIG_LEN];
    b[0..4].copy_from_slice(&[0x3B, 0xD0, 0x0B, 0xF6]);
    b[4] = 180;
    b[5] = 180;
    b[6] = 0x80;
    b[0x0A..0x0C].copy_from_slice(&300u16.to_be_bytes());
    b[0x0C] = 0x20;
    b[0x12] = 255;
    b[0x25] = 0x10;
    b[0x30..0x33].copy_from_slice(&[15, 6, 21]);
    b[0x35..0x3B].copy_from_slice(&[153, 49, 102, 98, 74, 102]);
    b[0x40..0x48].copy_from_slice(b"AXON*MAX");
    let config = ConfigBlock(b);
    ServoState {
        identity: Identity { raw: [3, 0x01, 0x01, 0x05] },
        kind: ServoKind::Aas,
        settings: Settings::decode(ServoKind::Aas, &config),
        config,
    }
}

fn build_menu(app: &NSApplication, mtm: MainThreadMarker) {
    let item = |title: &str, action: Option<Sel>, key: &str| unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    let main = NSMenu::new(mtm);

    let app_menu = NSMenu::new(mtm);
    app_menu.addItem(&item("Quit OpenAxon", Some(sel!(terminate:)), "q"));
    let app_item = item("", None, "");
    app_item.setSubmenu(Some(&app_menu));
    main.addItem(&app_item);

    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    edit.addItem(&item("Copy", Some(sel!(copy:)), "c"));
    edit.addItem(&item("Select All", Some(sel!(selectAll:)), "a"));
    let edit_item = item("Edit", None, "");
    edit_item.setSubmenu(Some(&edit));
    main.addItem(&edit_item);

    app.setMainMenu(Some(&main));
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("the GUI must run on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    build_menu(&app, mtm);

    let delegate = AppDelegate::new(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| {
        let _ = d.set(delegate);
    });
    app.run();
}

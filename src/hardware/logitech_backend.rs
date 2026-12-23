//! Polling rate of the Logitech PRO X3 SUPERSTRIKE through its wireless receiver.
//!
//! The receiver's USB ID does not say which mouse is paired with it, so the mouse is asked for its
//! name first, and only the model someone has reported on is driven. The mouse keeps its own
//! profiles in memory; while it follows one of those it refuses rate changes. Leaving the
//! profile can also change DPI, buttons and click settings, so it is switched off only when the user
//! allows it, only while another rate is needed, and the DPI is put back if it changed.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::hardware::devices::{
    ConnectionKind, LOGITECH_RECEIVER_NAME, LOGITECH_SUPERSTRIKE_NAME, LOGITECH_VENDOR_ID,
};
use crate::hardware::hidpp::{
    extended_rate, extended_rate_code, extended_rate_list, next_software_id, parse_reply, Payload,
    CONNECTION_WIRELESS, DEVICE_NAME, EXTENDED_DPI, EXTENDED_REPORT_RATE, LONG_LEN, LONG_REPORT,
    MODE_HOST, MODE_ONBOARD, ONBOARD_PROFILES, ROOT,
};
use crate::hardware::runtime::{
    BackendCapabilities, BackendError, DeviceRuntimeInfo, MouseBackend,
};
use crate::hardware::win_hid::{HidError, HidInputHandle, HidPlatform};

pub const LOGITECH_BACKEND_ID: &str = "logitech-superstrike";

/// What the mouse answers when asked for its name.
const DEVICE_NAME_REPLY: &str = "PRO X3 SUPERSTRIKE";
/// The receiver's slot the mouse is paired in.
const DEVICE_INDEX: u8 = 1;
const MAX_NAME_BYTES: usize = 64;

const TRIES: usize = 2;
const WRITE_TIMEOUT_MS: u32 = 500;
const REPLY_TIMEOUT: Duration = Duration::from_millis(500);
const READ_SLICE_MS: u32 = 10;
/// The link can need a moment after its rate changed.
const READBACK_TRIES: usize = 3;
const READBACK_PAUSE: Duration = Duration::from_millis(50);

/// A mouse that isn't supported is left alone this long before it is asked again.
const UNSUPPORTED_PAUSE: Duration = Duration::from_secs(5 * 60);
/// So is a rate the mouse refused. Another rate is still tried at once.
const REFUSED_PAUSE: Duration = Duration::from_secs(30);

/// The receiver's collections that carry HID++.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Channel {
    /// Takes the requests.
    path: String,
    /// Every collection a reply can come from, with its report length.
    listen_on: Vec<(String, u16)>,
}

/// A supported mouse, as it described itself.
#[derive(Debug, Clone)]
struct KnownMouse {
    rate_index: u8,
    rates: Vec<u32>,
}

/// The onboard profile was switched off by this app.
#[derive(Debug, Clone, Copy)]
struct Overridden {
    /// The rate the mouse has when it follows the profile.
    profile_rate: u32,
    g_hub_was_running: bool,
}

#[derive(Debug, Clone)]
struct RefusedRate {
    rate: u32,
    /// Whether the app was allowed to switch the onboard profile off.
    may_override: bool,
    message: String,
    since: Instant,
}

#[derive(Debug, Default)]
struct Remembered {
    channel: Option<Channel>,
    mouse: Option<KnownMouse>,
    unsupported: Option<(String, Instant)>,
    refused: Option<RefusedRate>,
    overridden: Option<Overridden>,
}

/// What outlives one check, so that a check on a known mouse is a single request.
#[derive(Debug, Default)]
pub struct LogitechCache(Mutex<Remembered>);

impl LogitechCache {
    fn lock(&self) -> MutexGuard<'_, Remembered> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why a request got no payload.
enum RequestError {
    /// The HID++ error code the mouse or the receiver answered with.
    Refused(u8),
    NoReply,
    Failed(BackendError),
}

impl From<RequestError> for BackendError {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::NoReply => BackendError::Transport(
                "The Logitech mouse did not answer. It may be asleep or switched off.".to_string(),
            ),
            RequestError::Refused(code) => BackendError::Protocol(format!(
                "The Logitech mouse is not available right now (HID++ error 0x{code:02X}). It may be asleep or switched off."
            )),
            RequestError::Failed(error) => error,
        }
    }
}

struct Listener {
    input: Box<dyn HidInputHandle>,
    buf: Vec<u8>,
}

type LogCallback = Box<dyn FnMut(&str) + Send>;

pub struct LogitechBackend<'a> {
    hid: &'a dyn HidPlatform,
    cache: Arc<LogitechCache>,
    device_info: DeviceRuntimeInfo,
    channel: Option<Channel>,
    listeners: Vec<Listener>,
    mouse: Option<KnownMouse>,
    may_override: bool,
    is_g_hub_running: fn() -> bool,
    log: Option<LogCallback>,
}

impl<'a> LogitechBackend<'a> {
    pub fn new(hid: &'a dyn HidPlatform, cache: Arc<LogitechCache>, product_id: u16) -> Self {
        let known = cache.lock().mouse.is_some();
        let name = if known {
            LOGITECH_SUPERSTRIKE_NAME
        } else {
            LOGITECH_RECEIVER_NAME
        };
        Self {
            hid,
            cache,
            device_info: DeviceRuntimeInfo {
                vendor_id: LOGITECH_VENDOR_ID,
                product_id,
                serial_number: None,
                product_name: Some(name.to_string()),
                path: None,
            },
            channel: None,
            listeners: Vec::new(),
            mouse: None,
            may_override: false,
            is_g_hub_running: || false,
            log: None,
        }
    }

    /// `allowed` lets it switch the onboard profile off when the mouse refuses a rate because of it.
    pub fn overriding_onboard_profile(
        mut self,
        allowed: bool,
        is_g_hub_running: fn() -> bool,
    ) -> Self {
        self.may_override = allowed;
        self.is_g_hub_running = is_g_hub_running;
        self
    }

    pub fn with_logger(mut self, log: impl FnMut(&str) + Send + 'static) -> Self {
        self.log = Some(Box::new(log));
        self
    }

    fn log(&mut self, message: &str) {
        if let Some(log) = &mut self.log {
            log(message);
        }
    }

    /// Switches the onboard profile back on if this app switched it off.
    pub fn restore_onboard_profile(&mut self) -> Result<(), BackendError> {
        if self.cache.lock().overridden.is_none() {
            return Ok(());
        }
        self.discover()?;
        let result = self.open().and_then(|()| {
            // The remembered mouse may be out of date, and this writes.
            self.identify()?;
            self.hand_back()
        });
        self.close();
        result
    }

    fn find_channel(&self, paths: &[(String, Option<u8>)]) -> Result<Channel, BackendError> {
        let mut candidates = Vec::new();
        for (path, interface) in paths {
            let Ok(caps) = self.hid.inspect_caps(path) else {
                continue;
            };
            if caps.usage_page >= 0xFF00 && caps.input_report_byte_length > 0 {
                candidates.push((path, *interface, caps));
            }
        }
        let long = candidates
            .iter()
            .find(|(_, _, caps)| {
                usize::from(caps.output_report_byte_length) == LONG_LEN
                    && usize::from(caps.input_report_byte_length) == LONG_LEN
            })
            .ok_or_else(|| {
                BackendError::NotFound(
                    "The Logitech receiver's settings interface was not found".to_string(),
                )
            })?;
        Ok(Channel {
            path: long.0.clone(),
            // Errors can come from the short-report collection next to it.
            listen_on: candidates
                .iter()
                .filter(|(_, interface, _)| *interface == long.1)
                .map(|(path, _, caps)| ((*path).clone(), caps.input_report_byte_length))
                .collect(),
        })
    }

    fn request(
        &mut self,
        feature_index: u8,
        function: u8,
        params: &[u8],
    ) -> Result<Payload, RequestError> {
        let failed = |e: HidError| RequestError::Failed(BackendError::Transport(e.to_string()));
        let Some(channel) = self.channel.as_ref() else {
            return Err(RequestError::Failed(BackendError::NotFound(
                "The Logitech receiver was not found".to_string(),
            )));
        };
        let mut request = [0u8; LONG_LEN];
        request[0] = LONG_REPORT;
        request[1] = DEVICE_INDEX;
        request[2] = feature_index;
        request[3] = (function << 4) | next_software_id();
        request[4..4 + params.len()].copy_from_slice(params);

        for _ in 0..TRIES {
            match self
                .hid
                .write_output_report(&channel.path, &request, WRITE_TIMEOUT_MS)
            {
                // A write that timed out may still have reached the mouse.
                Ok(()) | Err(HidError::Timeout(_)) => {}
                Err(e) => return Err(failed(e)),
            }
            let deadline = Instant::now() + REPLY_TIMEOUT;
            while Instant::now() < deadline {
                for listener in &mut self.listeners {
                    let mut wait = READ_SLICE_MS;
                    // Empty this listener's queue before moving on to the next.
                    while Instant::now() < deadline {
                        match listener.input.read_timeout(&mut listener.buf, wait) {
                            Ok(n) => match parse_reply(&request, &listener.buf[..n]) {
                                Some(Ok(payload)) => return Ok(payload),
                                Some(Err(code)) => return Err(RequestError::Refused(code)),
                                None => wait = 0,
                            },
                            Err(HidError::Timeout(_)) => break,
                            Err(e) => return Err(failed(e)),
                        }
                    }
                }
            }
        }
        Err(RequestError::NoReply)
    }

    /// Where the mouse has a feature, or `None` when it doesn't have it.
    fn look_up(&mut self, feature: u16) -> Result<Option<u8>, RequestError> {
        // The root feature is always at index 0.
        let index = self.request(ROOT as u8, 0, &feature.to_be_bytes())?[0];
        // Older receivers read higher bytes as register commands.
        Ok((1..0x80).contains(&index).then_some(index))
    }

    fn read_name(&mut self) -> Result<String, RequestError> {
        let Some(index) = self.look_up(DEVICE_NAME)? else {
            return Ok(String::new());
        };
        let length = usize::from(self.request(index, 0, &[])?[0]).min(MAX_NAME_BYTES);
        let mut name = Vec::new();
        while name.len() < length {
            let chunk = self.request(index, 1, &[name.len() as u8])?;
            let wanted = chunk.len().min(length - name.len());
            name.extend_from_slice(&chunk[..wanted]);
        }
        let printable = |b: &u8| b.is_ascii_graphic() || *b == b' ';
        let name: String = name.into_iter().filter(printable).map(char::from).collect();
        Ok(name.trim().to_string())
    }

    /// Asks the paired mouse what it is. Only a supported one is returned.
    fn identify(&mut self) -> Result<KnownMouse, BackendError> {
        let name = self.read_name()?;
        if !name.eq_ignore_ascii_case(DEVICE_NAME_REPLY) {
            let shown = if name.is_empty() {
                "This Logitech mouse"
            } else {
                &name
            };
            let message = format!("{shown} is not supported yet");
            self.cache.lock().unsupported = Some((message.clone(), Instant::now()));
            return Err(BackendError::Unsupported(message));
        }
        let rate_index = self.look_up(EXTENDED_REPORT_RATE)?.ok_or_else(|| {
            BackendError::Protocol("The Logitech mouse has no polling-rate setting".to_string())
        })?;
        let rates = extended_rate_list(&self.request(rate_index, 1, &[])?);
        if rates.is_empty() {
            return Err(BackendError::Protocol(
                "The Logitech mouse did not say which polling rates it supports".to_string(),
            ));
        }
        Ok(KnownMouse { rate_index, rates })
    }

    fn known_mouse(&self) -> Result<KnownMouse, BackendError> {
        self.mouse.clone().ok_or_else(|| {
            BackendError::NotFound("The Logitech mouse was not identified".to_string())
        })
    }

    fn read_rate(&mut self) -> Result<u32, BackendError> {
        let index = self.known_mouse()?.rate_index;
        let code = self.request(index, 2, &[CONNECTION_WIRELESS])?[0];
        extended_rate(code).ok_or_else(|| {
            BackendError::Protocol(format!(
                "The Logitech mouse returned an unknown polling-rate value 0x{code:02X}"
            ))
        })
    }

    /// The rate the mouse reports after a change. The first answers can be missing or old.
    fn read_back(&mut self, wanted: u32) -> Result<u32, BackendError> {
        let mut last = self.read_rate();
        for _ in 1..READBACK_TRIES {
            if matches!(last, Ok(rate) if rate == wanted) {
                break;
            }
            std::thread::sleep(READBACK_PAUSE);
            last = self.read_rate();
        }
        last
    }

    fn follows_onboard_profile(&mut self) -> bool {
        let Ok(Some(index)) = self.look_up(ONBOARD_PROFILES) else {
            return false;
        };
        matches!(self.request(index, 2, &[]), Ok(payload) if payload[0] == MODE_ONBOARD)
    }

    /// Explains a rate that was not taken, and remembers it so it isn't sent again every check.
    fn refuse(&mut self, rate: u32, detail: &str) -> BackendError {
        let message = if self.follows_onboard_profile() {
            format!("The mouse can't switch to {rate} Hz while it uses its onboard memory profile. Turn off On-Board Memory Mode for it in G HUB, or let the app switch the profile off in Settings.")
        } else {
            format!("The mouse did not switch to {rate} Hz ({detail})")
        };
        self.remember_refusal(rate, &message);
        BackendError::Protocol(message)
    }

    fn remember_refusal(&mut self, rate: u32, message: &str) {
        self.cache.lock().refused = Some(RefusedRate {
            rate,
            may_override: self.may_override,
            message: message.to_string(),
            since: Instant::now(),
        });
    }

    /// Asks for a rate and checks that it was taken. The inner error says why it was not.
    fn try_rate(
        &mut self,
        rate_index: u8,
        code: u8,
        rate: u32,
    ) -> Result<Result<(), String>, BackendError> {
        match self.request(rate_index, 3, &[code]) {
            // The answer can get lost while the link changes its rate, so the read decides.
            Ok(_) | Err(RequestError::NoReply) => {}
            Err(RequestError::Refused(error)) => {
                return Ok(Err(format!("HID++ error 0x{error:02X}")));
            }
            Err(RequestError::Failed(error)) => return Err(error),
        }
        let actual = self.read_back(rate)?;
        Ok(if actual == rate {
            Ok(())
        } else {
            Err(format!("it stays at {actual} Hz"))
        })
    }

    fn set_profile_mode(&mut self, mode: u8) -> Result<(), BackendError> {
        let index = self.look_up(ONBOARD_PROFILES)?.ok_or_else(|| {
            BackendError::Protocol("The Logitech mouse has no onboard profiles".to_string())
        })?;
        self.request(index, 1, &[mode])?;
        if self.request(index, 2, &[])?[0] != mode {
            return Err(BackendError::Protocol(
                "The Logitech mouse did not switch its onboard profile".to_string(),
            ));
        }
        Ok(())
    }

    /// Horizontal DPI, vertical DPI and lift-off setting, as the mouse takes them back.
    fn read_dpi(&mut self, index: u8) -> Result<[u8; 5], RequestError> {
        // Sensor, horizontal, its default, vertical, its default, lift-off.
        let p = self.request(index, 5, &[0])?;
        Ok([p[1], p[2], p[5], p[6], p[9]])
    }

    /// Switches the onboard profile off, and keeps the DPI it had set.
    fn override_profile(&mut self) -> Result<(), BackendError> {
        let profile_rate = self.read_rate()?;
        let dpi = match self.look_up(EXTENDED_DPI)? {
            Some(index) => Some((index, self.read_dpi(index)?)),
            None => None,
        };
        let g_hub_was_running = (self.is_g_hub_running)();
        // Remembered first: the mouse may switch even when its answer gets lost.
        self.cache.lock().overridden = Some(Overridden {
            profile_rate,
            g_hub_was_running,
        });
        self.set_profile_mode(MODE_HOST)?;
        self.log(&format!(
            "Switched the Logitech onboard profile off (its rate is {profile_rate} Hz)"
        ));
        if let Some((index, before)) = dpi {
            if let Err(error) = self.keep_dpi(index, before) {
                // Better the wrong polling rate than the wrong DPI.
                self.hand_back()?;
                return Err(error);
            }
        }
        Ok(())
    }

    fn keep_dpi(&mut self, index: u8, before: [u8; 5]) -> Result<(), BackendError> {
        let after = self.read_dpi(index)?;
        if after == before {
            return Ok(());
        }
        let [xh, xl, yh, yl, lift_off] = before;
        self.request(index, 6, &[0, xh, xl, yh, yl, lift_off])?;
        if self.read_dpi(index)? != before {
            return Err(BackendError::Protocol(
                "The mouse did not keep its DPI without its onboard profile".to_string(),
            ));
        }
        self.log(&format!(
            "Put the Logitech mouse's DPI back to {} (it had changed to {})",
            u16::from_be_bytes([xh, xl]),
            u16::from_be_bytes([after[0], after[1]]),
        ));
        Ok(())
    }

    /// Switches the onboard profile back on, unless G HUB has been started since and controls the
    /// mouse now.
    fn hand_back(&mut self) -> Result<(), BackendError> {
        let Some(overridden) = self.cache.lock().overridden else {
            return Ok(());
        };
        if overridden.g_hub_was_running || !(self.is_g_hub_running)() {
            self.set_profile_mode(MODE_ONBOARD)?;
            self.log("Switched the Logitech onboard profile back on");
        }
        self.cache.lock().overridden = None;
        Ok(())
    }

    /// Forgets the mouse, so the next check asks again what is there.
    fn forget_mouse(&mut self) {
        self.mouse = None;
        self.cache.lock().mouse = None;
    }
}

impl MouseBackend for LogitechBackend<'_> {
    fn id(&self) -> &'static str {
        LOGITECH_BACKEND_ID
    }

    fn name(&self) -> Option<&str> {
        self.device_info.product_name.as_deref()
    }

    fn connection(&self) -> Option<ConnectionKind> {
        Some(ConnectionKind::Wireless)
    }

    fn can_write(&self) -> bool {
        true
    }

    fn supported_rates(&self) -> &[u32] {
        self.mouse.as_ref().map_or(&[], |mouse| &mouse.rates)
    }

    fn is_8k_compatible(&self) -> bool {
        self.supported_rates().contains(&8000)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }

    fn device_info(&self) -> &DeviceRuntimeInfo {
        &self.device_info
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let paths: Vec<(String, Option<u8>)> = self
            .hid
            .enumerate(LOGITECH_VENDOR_ID, self.device_info.product_id)
            .map_err(|e| BackendError::Transport(e.to_string()))?
            .into_iter()
            .map(|d| (d.path.clone(), d.interface_number()))
            .collect();
        let remembered = self.cache.lock().channel.clone();
        let present = |channel: &Channel| {
            let mut wanted = channel.listen_on.iter();
            wanted.all(|(path, _)| paths.iter().any(|(p, _)| p == path))
        };
        let channel = match remembered.filter(present) {
            Some(channel) => channel,
            None => {
                {
                    let mut cache = self.cache.lock();
                    // Plugging the receiver in again does not give the mouse its profile back.
                    let overridden = cache.overridden;
                    *cache = Remembered {
                        overridden,
                        ..Remembered::default()
                    };
                }
                let channel = self.find_channel(&paths)?;
                self.cache.lock().channel = Some(channel.clone());
                channel
            }
        };
        self.device_info.path = Some(channel.path.clone());
        self.channel = Some(channel);
        Ok(())
    }

    fn open(&mut self) -> Result<(), BackendError> {
        let unsupported = self.cache.lock().unsupported.clone();
        if let Some((message, since)) = unsupported {
            if since.elapsed() < UNSUPPORTED_PAUSE {
                return Err(BackendError::Unsupported(message));
            }
            self.cache.lock().unsupported = None;
        }
        let channel = self.channel.clone().ok_or_else(|| {
            BackendError::NotFound("The Logitech receiver was not found".to_string())
        })?;
        self.close();
        for (path, length) in &channel.listen_on {
            let input = self
                .hid
                .open_input(path)
                .map_err(|e| BackendError::Transport(e.to_string()))?;
            self.listeners.push(Listener {
                input,
                buf: vec![0; usize::from(*length)],
            });
        }
        let known = self.cache.lock().mouse.clone();
        let mouse = match known {
            Some(mouse) => mouse,
            None => {
                let mouse = self.identify()?;
                self.cache.lock().mouse = Some(mouse.clone());
                mouse
            }
        };
        self.mouse = Some(mouse);
        self.device_info.product_name = Some(LOGITECH_SUPERSTRIKE_NAME.to_string());
        Ok(())
    }

    fn close(&mut self) {
        for mut listener in self.listeners.drain(..) {
            listener.input.close();
        }
    }

    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        let rate = self.read_rate();
        if rate.is_err() {
            self.forget_mouse();
        }
        rate
    }

    fn set_polling_rate(&mut self, rate: u32) -> Result<u32, BackendError> {
        let refused = self.cache.lock().refused.clone();
        if let Some(refused) = refused {
            if refused.rate == rate
                && refused.may_override == self.may_override
                && refused.since.elapsed() < REFUSED_PAUSE
            {
                return Err(BackendError::Protocol(refused.message));
            }
        }
        // Another mouse may have been paired since. Its setting at the same index could be
        // anything, so nothing is written before the mouse has said again what it is.
        let mouse = match self.identify() {
            Ok(mouse) => mouse,
            Err(error) => {
                self.forget_mouse();
                return Err(error);
            }
        };
        self.mouse = Some(mouse.clone());
        self.cache.lock().mouse = Some(mouse.clone());

        let code = extended_rate_code(rate)
            .filter(|_| mouse.rates.contains(&rate))
            .ok_or_else(|| {
                BackendError::Protocol(format!("The mouse does not offer {rate} Hz wirelessly"))
            })?;
        let overridden = self.cache.lock().overridden;
        if overridden.is_some_and(|o| o.profile_rate == rate) {
            self.hand_back()?;
            if self.read_back(rate)? == rate {
                self.cache.lock().refused = None;
                return Ok(rate);
            }
        }
        let mut result = self.try_rate(mouse.rate_index, code, rate)?;
        if result.is_err() && self.may_override && self.follows_onboard_profile() {
            if let Err(error) = self.override_profile() {
                // Trying again at every check would keep switching the profile off and on.
                if let BackendError::Protocol(message) = &error {
                    self.remember_refusal(rate, message);
                }
                return Err(error);
            }
            result = self.try_rate(mouse.rate_index, code, rate)?;
        }
        if let Err(detail) = result {
            return Err(self.refuse(rate, &detail));
        }
        self.cache.lock().refused = None;
        Ok(rate)
    }
}

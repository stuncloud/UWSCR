use url::Url;
use util::winapi::show_message;
use util::write_locale;
use util::error::{
    Locale, CURRENT_LOCALE,
    UWSCRErrorTitle,
};
use crate::{
    error::{UError, UErrorKind, UErrorMessage},
    Evaluator,
    object::{
        Object, Function,
        browser::{RuntimeResult, RemoteObject0},
    },
    builtins::{
        U32Ext,
        dialog::FormOptions,
        BuiltinFuncError,
    },
};
use parser::ast::Expression;

use std::os::raw::c_void;
use std::path::PathBuf;
use std::sync::mpsc::{SendError, RecvError};
use std::sync::{
    Arc, Mutex, OnceLock, RwLock, mpsc,
    atomic::{AtomicBool, Ordering},
    LazyLock,
};
use std::cell::LazyCell;
use std::fmt;
use std::thread::{JoinHandle, spawn};
use std::collections::HashMap;

use windows::{
    core::{self, w, PCWSTR, PWSTR, HSTRING, HRESULT},
    Win32::{
        Foundation::{
            HWND, LPARAM, WPARAM, LRESULT, RECT, SIZE,
        },
        UI::{
            WindowsAndMessaging as wm,
            Input::KeyboardAndMouse as km,
        },
        Graphics::{Gdi, Dwm},
        System::{
            LibraryLoader::GetModuleHandleW,
            WinRT::EventRegistrationToken,
            Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        },

    }
};
use webview2_com::{
    CreateCoreWebView2EnvironmentCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler,
    WebMessageReceivedEventHandler,
    CallDevToolsProtocolMethodCompletedHandler,
    NavigationCompletedEventHandler,
    ExecuteScriptCompletedHandler,
    wait_with_pump,
};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2,ICoreWebView2Controller,ICoreWebView2Environment,
    // ICoreWebView2WebMessageReceivedEventHandler,
    CreateCoreWebView2Environment,
};
use serde_json::{Value, json};
use serde::Deserialize;

struct ComInitializer;
impl ComInitializer {
    fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        Self
    }
}
impl Drop for ComInitializer {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WebViewError {
    /// WebView2 Runtimeがない
    EnvironmentNotFound,
    Win32(String),
    WebView2Com(String),
    JsonError(String),
    ArgConversionError(String),
    ArgumentError(String),
    RecvError(String),
    SendError(String),
    HtmlFileError(String),
    /// フォームオブジェクトのメンバではない
    InvalidFormMember(String),
    JavaScriptError(String),
    NotRemoteObject,
    RemoteObjectError(String),
    /// htmlファイルのパスをURLに変換できない
    FailedToConvertFilePathToUrl,
    /// フォームが閉じられている
    FormIsClosed,
    /// ICoreWebView2Controllerがない
    ControllerNotFound,
    /// ICoreWebView2がない
    CoreNotFound,
    /// LRESULTがぬるぽ
    FailedToGetValueFromWindow,
    /// WebViewStateがウィンドウに紐付けられていない
    WebViewStateUnavailable,
}
impl fmt::Display for WebViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WebViewError::EnvironmentNotFound => write_locale!(f,
                "Microsoft Edge WebView2 Runtimeがインストールされていません",
                "Microsoft Edge WebView2 Runtime is not installed"
            ),
            WebViewError::Win32(err) => write!(f, "Win32 Error: {err}"),
            WebViewError::JsonError(err) => write!(f, "Json Error: {err}"),
            WebViewError::ArgConversionError(msg) => write_locale!(f,
                "引数をjson形式に変換できませんでした ({msg})",
                "Failed to convert argument value to json: {msg}",
            ),
            WebViewError::ArgumentError(err) => write!(f, "{err}"),
            WebViewError::WebView2Com(err) => write!(f, "webview2-com Error: {err}"),
            WebViewError::RecvError(err) => write!(f, "Mpsc Receiver Error: {err}"),
            WebViewError::SendError(err) => write!(f, "Mpsc Sender Error: {err}"),
            WebViewError::HtmlFileError(err) => write!(f, "{err}"),
            WebViewError::InvalidFormMember(err) => write_locale!(f,
                "Formオブジェクトのメンバではありません: {err}",
                "{err} is not a member of the Form object",
            ),
            WebViewError::JavaScriptError(err) => write!(f, "{err}"),
            WebViewError::NotRemoteObject => write_locale!(f,
                "RemoteObjectではありません",
                "Object is not a RemoteObject"
            ),
            WebViewError::RemoteObjectError(err) => write!(f, "{err}"),
            WebViewError::FormIsClosed => write_locale!(f,
                "フォームが閉じられているためアクセスできません",
                "Form has been closed"
            ),
            WebViewError::ControllerNotFound => write_locale!(f,
                "WebViewコントローラが見つかりません",
                "Missing ICoreWebView2Controller"
            ),
            WebViewError::CoreNotFound => write_locale!(f,
                "WebViewコアが見つかりません",
                "Missing ICoreWebView2"
            ),
            WebViewError::FailedToConvertFilePathToUrl => write_locale!(f,
                "ファイルパスをURLに変換できません",
                "Failed to convert file path to url"
            ),
            WebViewError::FailedToGetValueFromWindow => write_locale!(f,
                "フォームからのデータ受信に失敗しました",
                "Failed to get value from window"
            ),
            WebViewError::WebViewStateUnavailable => write_locale!(f,
                "WebViewStateが未登録",
                "WebViewState is unavailable"
            ),
        }
    }
}
const CUSTOMER: i32 = 0x20000000;
const CORE_IS_MISSING: HRESULT = HRESULT(CUSTOMER + 1);
const MPSC_SENDER_ERROR: HRESULT = HRESULT(CUSTOMER + 2);
const MPSC_RECEIVER_ERROR: HRESULT = HRESULT(CUSTOMER + 3);
const MISSING_ENVIRONMENT: HRESULT = HRESULT(CUSTOMER + 4);
const MISSING_CONTROLLER: HRESULT = HRESULT(CUSTOMER + 5);
const JSON_DESERIALIZE_FAILED: HRESULT = HRESULT(CUSTOMER + 6);
const JAVASCRIPT_ERROR: HRESULT = HRESULT(CUSTOMER + 7);
const STATE_UNAVAILABLE: HRESULT = HRESULT(CUSTOMER + 8);

impl From<core::Error> for WebViewError {
    fn from(value: core::Error) -> Self {
        match value.code() {
            CORE_IS_MISSING => Self::FormIsClosed,
            MPSC_SENDER_ERROR => Self::SendError(value.message().to_string()),
            MPSC_RECEIVER_ERROR => Self::RecvError(value.message().to_string()),
            MISSING_ENVIRONMENT => Self::EnvironmentNotFound,
            MISSING_CONTROLLER => Self::ControllerNotFound,
            JSON_DESERIALIZE_FAILED => Self::JsonError(value.message().to_string()),
            JAVASCRIPT_ERROR => Self::JavaScriptError(value.message().to_string()),
            STATE_UNAVAILABLE => Self::WebViewStateUnavailable,
            _ => Self::Win32(value.to_string())
        }
    }
}
impl From<webview2_com::Error> for WebViewError {
    fn from(err: webview2_com::Error) -> Self {
        match err {
            webview2_com::Error::WindowsError(error) => error.into(),
            err => Self::WebView2Com(err.to_string()),
        }
    }
}
impl From<serde_json::Error> for WebViewError {
    fn from(err: serde_json::Error) -> Self {
        Self::JsonError(err.to_string())
    }
}
impl From<mpsc::RecvError> for WebViewError {
    fn from(err: mpsc::RecvError) -> Self {
        Self::RecvError(err.to_string())
    }
}
impl<T> From<mpsc::SendError<T>> for WebViewError {
    fn from(err: mpsc::SendError<T>) -> Self {
        Self::SendError(err.to_string())
    }
}
impl From<std::io::Error> for WebViewError {
    fn from(err: std::io::Error) -> Self {
        Self::HtmlFileError(err.to_string())
    }
}
impl From<WebViewError> for UError {
    fn from(err: WebViewError) -> Self {
        UError::new(UErrorKind::FormError, UErrorMessage::FormError(err))
    }
}
impl From<WebViewError> for BuiltinFuncError {
    fn from(err: WebViewError) -> Self {
        Self::UError(err.into())
    }
}

type WebViewResult<T> = std::result::Result<T, WebViewError>;
static REGISTER_CLASS: OnceLock<core::Result<()>> = OnceLock::new();
const FORM_CLASS_NAME: PCWSTR = w!("UWSCR.Form");

thread_local! {
    static WEBVIEW_STATE: LazyCell<RwLock<Option<WebViewState>>> = LazyCell::new(|| RwLock::new(None));
    static EVENT_HANDLERS: LazyCell<RwLock<Option<DomEventHandler>>> = LazyCell::new(|| RwLock::new(None));
}
static WEBVIEW_RESULT: LazyLock<Mutex<HashMap<isize, Result<FormValue, WebViewError>>>> = LazyLock::new(|| {
    Mutex::new(HashMap::new())
});

#[derive(Debug)]
pub struct FormThreadHandle {
    handle: Option<JoinHandle<()>>,
    hwnd: HWND,
}
impl FormThreadHandle {
    fn new(handle: JoinHandle<()>, hwnd: HWND) -> Self {
        Self { handle: Some(handle), hwnd }
    }
    fn wait(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
impl Drop for FormThreadHandle {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            WebViewForm::close_(self.hwnd);
            let _ = handle.join();
        }
    }
}

#[derive(Debug, Clone)]
pub struct WebViewForm {
    hwnd: HWND,
    size_fixed: Arc<AtomicBool>,
    handle: Arc<RwLock<FormThreadHandle>>,
}
impl fmt::Display for WebViewForm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebViewForm({})", self.hwnd.0)
    }
}
impl PartialEq for WebViewForm {
    fn eq(&self, other: &Self) -> bool {
        self.hwnd == other.hwnd
    }
}
impl WebViewForm {
    /// 別スレッドでウィンドウを作成しメッセージループで待機
    pub fn start(title: String, size: FormSize, opt: u32, path: String, evaluator: &Evaluator) -> WebViewResult<Self> {
        let no_hide = opt.includes(FormOptions::FOM_NOHIDE);
        let no_submit = opt.includes(FormOptions::FOM_NOSUBMIT);
        let is_visible = ! opt.includes(FormOptions::FOM_FORMHIDE);
        let evaluator = evaluator.clone();
        let (sender, receiver) = mpsc::channel();

        let handle = spawn(move || {
            let _com = ComInitializer::new();
            unsafe {
                match WebViewState::new(path, evaluator, no_submit, no_hide) {
                    Ok(state) => {
                        WebViewState::store_state(state);
                        match Self::create(title, size, opt) {
                            Ok(hwnd) => {
                                let _ = sender.send(Ok(hwnd));
                                Self::message_loop();
                            },
                            Err(err) => {
                                let _ = sender.send(Err(err));
                            },
                        }
                    },
                    Err(err) => {
                        let _ = sender.send(Err(err));
                    },
                }
            }
        });
        let result = receiver.recv()
            .map_err(|e| WebViewError::RecvError(e.to_string()))?;
        let hwnd = result?;
        let handle = FormThreadHandle::new(handle, hwnd);
        let form = Self {
            hwnd,
            size_fixed: Arc::new(AtomicBool::new(false)),
            handle: Arc::new(RwLock::new(handle)),
        };
        if is_visible {
            form.fix_window_rect();
        }
        Ok(form)
    }
    /// JoinHandleの終了を待つ
    pub fn wait(&self) -> WebViewResult<Object> {
        let mut handle = self.handle.write().unwrap();
        handle.wait();
        match WebViewState::get_form_result(self.hwnd) {
            Some(result) => result.map(Into::into),
            None => Ok(Object::Empty),
        }

    }
    unsafe fn create(title: String, size: FormSize, opt: u32) -> WebViewResult<HWND> {
        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            REGISTER_CLASS.get_or_init(|| {
                let class = wm::WNDCLASSEXW {
                    cbSize: std::mem::size_of::<wm::WNDCLASSEXW>() as u32,
                    style: wm::CS_HREDRAW|wm::CS_VREDRAW,
                    lpfnWndProc: Some(Self::wndproc),
                    // cbClsExtra: todo!(),
                    // cbWndExtra: todo!(),
                    hInstance: hinstance.into(),
                    hIcon: wm::LoadIconW(hinstance, PCWSTR(1 as _))?,
                    // hCursor: wm::LoadCursorW(hinstance, wm::IDC_ARROW)?,
                    // hbrBackground: todo!(),
                    // lpszMenuName: todo!(),
                    lpszClassName: FORM_CLASS_NAME,
                    // hIconSm: wm::LoadIconW(hinstance, PCWSTR(1 as _))?,
                    ..Default::default()
                };
                wm::RegisterClassExW(&class);
                Ok(())
            }).clone()?;

            let title = HSTRING::from(title);
            let dwstyle = Self::new_style(opt);
            let dwexstyle = Self::new_ex_style(opt);


            let hwnd = wm::CreateWindowExW(
                dwexstyle,
                FORM_CLASS_NAME,
                &title,
                dwstyle,
                size.x, size.y, size.w, size.h,
                None,
                None,
                hinstance,
                None,
            );
            Ok(hwnd)
        }
    }
    fn new_style(opt: u32) -> wm::WINDOW_STYLE {
        let mut style = wm::WS_OVERLAPPED|wm::WS_CAPTION;
        if ! opt.includes(FormOptions::FOM_NOICON) {
            style |= wm::WS_SYSMENU;
        }
        if opt.includes(FormOptions::FOM_MINIMIZE) {
            style |= wm::WS_MINIMIZEBOX;
        }
        if opt.includes(FormOptions::FOM_MAXIMIZE) {
            style |= wm::WS_MAXIMIZEBOX;
        }
        if opt.includes(FormOptions::FOM_MAXIMIZE) {
            style |= wm::WS_MAXIMIZEBOX;
        }
        if ! opt.includes(FormOptions::FOM_NORESIZE) {
            style |= wm::WS_SIZEBOX;
        }
        if ! opt.includes(FormOptions::FOM_FORMHIDE) {
            style |= wm::WS_VISIBLE;
        }
        style
    }
    fn new_ex_style(opt: u32) -> wm::WINDOW_EX_STYLE {
        let mut style = wm::WINDOW_EX_STYLE::default();
        if opt.includes(FormOptions::FOM_TOPMOST) {
            style |= wm::WS_EX_TOPMOST;
        }
        if opt.includes(FormOptions::FOM_NOTASKBAR) {
            style |= wm::WS_EX_TOOLWINDOW;
        }
        style
    }
    fn fix_window_rect(&self) {
        let hwnd = self.hwnd;
        if ! self.size_fixed.load(Ordering::SeqCst) {
            unsafe {
                // AEROが有効であれば座標やサイズを補正する
                if Dwm::DwmIsCompositionEnabled().unwrap_or_default().as_bool() {
                    // 見た目のRECT
                    let mut drect = RECT::default();
                    let pvattribute = &mut drect as *mut RECT as *mut std::ffi::c_void;
                    let cbattribute = std::mem::size_of::<RECT>() as u32;
                    if Dwm::DwmGetWindowAttribute(hwnd, Dwm::DWMWA_EXTENDED_FRAME_BOUNDS, pvattribute, cbattribute).is_ok() {
                        let mut wrect = RECT::default();
                        let _ = wm::GetWindowRect(hwnd, &mut wrect);
                        let x = wrect.left - (drect.left - wrect.left);
                        let y = wrect.top - (drect.top - wrect.top);
                        let dw = drect.right - drect.left;
                        let ww = wrect.right - wrect.left;
                        let nwidth = ww - (dw - ww);
                        let dh = drect.bottom - drect.top;
                        let wh = wrect.bottom - wrect.top;
                        let nheight = wh - (dh - wh);
                        let _ = wm::MoveWindow(hwnd, x, y, nwidth, nheight, true);
                    }
                }
            }
            self.size_fixed.store(true, Ordering::SeqCst);
        }
    }
    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                wm::WM_CREATE => {
                    let result = WebViewState::use_state_mut(|state| {
                        state.init(hwnd)
                    });
                    if let Err(err) = result {
                        WebViewState::set_error_and_post_quit_message(hwnd, err);
                        LRESULT(-1)
                    } else {
                        LRESULT(0)
                    }
                },
                wm::WM_SIZE => {
                    if let Ok(size) = Self::get_size(hwnd) {
                        WebViewState::invoke_controller_method(hwnd, |c| {
                            c.SetBounds(size.into_rect())
                        });
                    }
                    LRESULT(0)
                },
                CallFunctionOn::MESSAGE => {
                    let param = CallFunctionOn::from_lparam(lparam).0;
                    let result = WebViewState::invoke_devtools_protocol_method(hwnd, "Runtime.callFunctionOn", param);
                    CallFunctionOn::lresult(|| result)
                },
                PushEventHandler::MESSAGE => {
                    let peh = PushEventHandler::from_lparam(lparam);
                    WebViewState::push_event_handler(peh)
                }
                WebViewDocument::MESSAGE => {
                    WebViewDocument::lresult(|| {
                        WebViewState::invoke_runtime_evaluate(hwnd, "document")
                    })
                }
                Self::WM_APP_SUBMIT if WebViewState::close_on_submit() => {
                    Self::destroy(hwnd);
                    LRESULT(0)
                },
                Self::WM_APP_CLOSE |
                wm::WM_CLOSE => {
                    Self::destroy(hwnd);
                    LRESULT(0)
                },
                wm::WM_DESTROY => {
                    WebViewState::clean_up(hwnd);
                    wm::PostQuitMessage(0);
                    LRESULT(0)
                },
                Self::WM_APP_DESTROY => {
                    let _ = wm::DestroyWindow(hwnd);
                    LRESULT(0)
                },
                msg => wm::DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }
    const WM_APP_SUBMIT: u32 = wm::WM_APP + 1;
    const WM_APP_GET_DOCUMENT: u32 = wm::WM_APP + 2;
    const WM_APP_SET_EVENT: u32 = wm::WM_APP + 3;
    const WM_APP_CALL_FUNCTION_ON: u32 = wm::WM_APP + 4;
    const WM_APP_CLOSE: u32 = wm::WM_APP + 5;
    const WM_APP_DESTROY: u32 = wm::WM_APP + 6;

    /// 閉じて良さそうならDestroyWindowを呼ぶ
    fn destroy(hwnd: HWND) {
        unsafe {
            if WebViewState::cdp_is_in_progress() {
                WebViewState::pending_destroy();
            } else {
                let _ = wm::DestroyWindow(hwnd);
            }
        }
    }

    pub fn message_loop() {
        unsafe {
            let mut msg = wm::MSG::default();
            let hwnd = HWND::default();
            while wm::GetMessageW(&mut msg, hwnd, 0, 0).as_bool() {
                wm::TranslateMessage(&msg);
                wm::DispatchMessageW(&msg);
            }
        }
    }
    fn show(&self) {
        unsafe {
            wm::ShowWindow(self.hwnd, wm::SW_SHOW);
            self.fix_window_rect();
            Gdi::UpdateWindow(self.hwnd);
            km::SetFocus(self.hwnd);
        }
    }
    fn hide(&self) {
        unsafe {
            wm::ShowWindow(self.hwnd, wm::SW_HIDE);
        }
    }
    fn close(&self) {
        Self::close_(self.hwnd);
    }
    fn close_(hwnd: HWND) {
        unsafe {
            wm::SendMessageW(hwnd, Self::WM_APP_CLOSE, None, None);
        }
    }
    fn set_event_handler(&self, remote: WebViewRemoteObject, event: String, func: Function) -> WebViewResult<()> {
        let push = PushEventHandler(remote, event, func);
        push.send_message_with_self(self.hwnd)
    }
    /// Formオブジェクトのメソッドを実行する
    pub fn invoke_method(&self, name: &str, args: Vec<Object>) -> WebViewResult<Object> {
        match name.to_ascii_lowercase().as_str() {
            "wait" => {
                let value = self.wait()?;
                Ok(value)
            },
            "setvisible" => {
                let visible = args.as_bool(0).unwrap_or(true);
                if visible {
                    self.show();
                } else {
                    self.hide();
                }
                Ok(Object::Empty)
            },
            "close" => {
                self.close();
                Ok(Object::Empty)
            },
            "seteventhandler" => {
                let remote = args.as_remote(0)?;
                let event = args.as_string(1)?;
                let func = args.as_func(2)?;
                self.set_event_handler(remote, event, func)
                    .map(|_| Object::Empty)
            },
            _ => Err(WebViewError::InvalidFormMember(name.to_string()))
        }
    }
    /// Formオブジェクトのプロパティを得る
    pub fn get_property(&self, name: &str) -> WebViewResult<Object> {
        match name.to_ascii_lowercase().as_str() {
            "document" => {
                WebViewDocument::send_message(self.hwnd)
                    .map(Object::WebViewRemoteObject)
            },
            "hwnd" => {
                Ok(Object::Num(self.hwnd.0 as f64))
            }
            _ => Err(WebViewError::InvalidFormMember(name.to_string()))
        }
    }
    fn get_size(hwnd: HWND) -> core::Result<SIZE> {
        let rect = Self::get_client_rect(hwnd)?;
        let size = SIZE {
            cx: rect.right - rect.left,
            cy: rect.bottom - rect.top,
        };
        Ok(size)
    }
    fn get_client_rect(hwnd: HWND) -> core::Result<RECT> {
        unsafe {
            let mut rect = RECT::default();
            wm::GetClientRect(hwnd, &mut rect)?;
            Ok(rect)
        }
    }
}
pub struct FormSize {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}
impl FormSize {
    pub fn new(x: Option<i32>, y: Option<i32>, w: Option<i32>, h: Option<i32>) -> Self {
        Self {
            x: x.unwrap_or(wm::CW_USEDEFAULT),
            y: y.unwrap_or(wm::CW_USEDEFAULT),
            w: w.unwrap_or(wm::CW_USEDEFAULT),
            h: h.unwrap_or(wm::CW_USEDEFAULT),
        }
    }
}


#[derive(Deserialize)]
struct DomEvent {
    index: usize,
    params: Vec<Value>,
}
#[derive(Deserialize)]
struct SubmitEvent {
    submit: String,
    data: Vec<Value>,
}
impl From<SubmitEvent> for Value {
    fn from(val: SubmitEvent) -> Self {
        json!({
            "submit": val.submit,
            "data": val.data
        })
    }
}
enum EventMessage {
    Dom(DomEvent),
    Submit(SubmitEvent),
}

impl From<LPARAM> for WebViewState {
    fn from(value: LPARAM) -> Self {
        let ptr = value.0 as *const c_void as *mut Self;
        let boxed = unsafe { Box::from_raw(ptr) };
        *boxed
    }
}

struct WebViewState {
    controller: Option<ICoreWebView2Controller>,
    core: Option<ICoreWebView2>,
    /// 最初に開くページ
    first_page: HSTRING,
    /// WebMessageReceivedイベントのトークン
    webmsg_token: Option<EventRegistrationToken>,
    /// submitボタンが押されてもsubmitに割り当てられた処理(action)を行わない
    no_submit: bool,
    /// submitボタンが押されてもウィンドウを閉じない
    no_hide: bool,
    /// 実行中のcdp
    active_cdp: usize,
    /// Destroy待ちかどうか
    destroy_pending: bool,
}
impl WebViewState {
    fn new(
        path: impl Into<PathBuf>,
        evaluator: Evaluator,
        no_submit: bool,
        no_hide: bool,
    ) -> WebViewResult<Self> {
        let path = path.into();
        let buf = path.canonicalize()?;
        let uri = Url::from_file_path(&buf)
            .map_err(|_| WebViewError::FailedToConvertFilePathToUrl)?;
        EVENT_HANDLERS.with(|cell| {
            let mut handlers = cell.write().unwrap();
            handlers.replace(DomEventHandler::new(evaluator));
        });
        Ok(Self {
            controller: None,
            core: None,
            first_page: HSTRING::from(uri.as_str()),
            webmsg_token: None,
            no_submit,
            no_hide,
            active_cdp: 0,
            destroy_pending: false,
        })
    }
    fn clean_up(hwnd: HWND) {
        WEBVIEW_STATE.with(|cell| unsafe {
            let mut store = cell.write().unwrap();
            if let Some(mut this) = store.take() {
                if let Some(core) = this.core.take()
                && let Some(token) = this.webmsg_token.take() {
                    let _ = core.remove_WebMessageReceived(token);
                }
                if let Some(controller) = this.controller.take()
                && let Err(err) = controller.Close() {
                    Self::set_inner_error(hwnd, err);
                }
            }
        });
    }
    fn store_state(state: WebViewState) {
        WEBVIEW_STATE.with(|cell| {
            let mut store = cell.write().unwrap();
            store.replace(state);
        });
    }
    fn use_state<T>(f: impl FnOnce(&WebViewState) -> WebViewResult<T>) -> WebViewResult<T> {
        WEBVIEW_STATE.with(|cell| {
            let store = cell.read().unwrap();
            match store.as_ref() {
                Some(state) => f(state),
                None => Err(WebViewError::FormIsClosed),
            }
        })
    }
    fn use_state_mut<T>(f: impl FnOnce(&mut WebViewState) -> WebViewResult<T>) -> WebViewResult<T> {
        WEBVIEW_STATE.with(|cell| {
            let mut store = cell.write().unwrap();
            match store.as_mut() {
                Some(state) => f(state),
                None => Err(WebViewError::FormIsClosed),
            }
        })
    }
    fn can_destroy() -> bool {
        Self::use_state(|state| {
            Ok(state.destroy_pending && !state.cdp_is_in_progress_inner())
        }).unwrap_or_default()
    }
    fn pending_destroy() {
        let _ = Self::use_state_mut(|state| {
            state.destroy_pending = true;
            Ok(())
        });
    }
    fn post_destroy_window(hwnd: HWND) {
        unsafe {
            let _ = wm::PostMessageW(hwnd, WebViewForm::WM_APP_DESTROY, None, None);
        }
    }
    fn cdp_is_in_progress_inner(&self) -> bool {
        self.active_cdp > 0
    }
    fn cdp_is_in_progress() -> bool {
        Self::use_state(|state| Ok(state.cdp_is_in_progress_inner())).unwrap_or_default()
    }
    fn start_cdp() {
        let _ = Self::use_state_mut(|state| {
            state.active_cdp += 1;
            Ok(())
        });
    }
    fn end_cdp() {
        let _ = Self::use_state_mut(|state| {
            state.active_cdp = state.active_cdp.saturating_sub(1);
            Ok(())
        });
    }
    fn push_dom_event(func: Function) {
        EVENT_HANDLERS.with(|cell| {
            let mut store = cell.write().unwrap();
            if let Some(handlers) = store.as_mut() {
                handlers.push(func);
            }
        })
    }
    fn next_dom_event_index() -> usize {
        EVENT_HANDLERS.with(|cell| {
            let store = cell.read().unwrap();
            store.as_ref()
                .map(|handlers| handlers.len())
                .unwrap_or_default()
        })
    }
    fn handle_dom_event(dom: DomEvent, hwnd: HWND) -> Result<(), UError>{
        EVENT_HANDLERS.with(|cell| {
            let store = cell.read().unwrap();
            if let Some(handlers) = store.as_ref()
            && let Some((mut evaluator, f)) = handlers.get(dom.index) {
                let mut arguments = dom.params.into_iter()
                    .map(|v| {
                        match serde_json::from_value::<RemoteObject0>(v.clone()) {
                            Ok(remote0) => {
                                let remote = WebViewRemoteObject {
                                    hwnd,
                                    remote: remote0,
                                };
                                (Some(Expression::EmptyArgument), Object::WebViewRemoteObject(remote))
                            },
                            Err(_) => (Some(Expression::EmptyArgument), v.into()),
                        }
                    })
                    .collect::<Vec<_>>();
                arguments.resize(f.params.len(), (Some(Expression::EmptyArgument), Object::Empty));
                let result = f.invoke(&mut evaluator, arguments, None);
                if result.is_err() {
                    evaluator.clear();
                }
                result.map(|_| ())
            } else {
                Ok(())
            }
        })
    }

    fn invoke_controller_method<T>(hwnd: HWND, f: impl FnOnce(&ICoreWebView2Controller) -> core::Result<T>) {
        let result = Self::use_state(|state| {
            match state.controller.as_ref() {
                Some(controller) => f(controller).map_err(Into::into),
                None => Err(WebViewError::ControllerNotFound),
            }
        });
        if let Err(err) = result {
            Self::set_error_and_post_quit_message(hwnd, err);
        }
    }
    fn invoke_core_method<T>(f: impl FnOnce(&ICoreWebView2) -> WebViewResult<T>) -> WebViewResult<T> {
        Self::use_state(|state| {
            match state.core.as_ref() {
                Some(core) => f(core),
                None => Err(WebViewError::ControllerNotFound),
            }
        })
    }
    fn invoke_devtools_protocol_method(hwnd: HWND, method: &str, param: Value) -> WebViewResult<WebViewRemoteObject> {
        let core2 = Self::invoke_core_method(|core| {
            Ok(core.clone())
        })?;
        Self::invoke_devtools_protocol_method_inner(hwnd, core2, method, param)
    }
    fn invoke_devtools_protocol_method_inner(hwnd: HWND, core: ICoreWebView2, method: &str, param: Value) -> WebViewResult<WebViewRemoteObject> {
        Self::start_cdp();
        let methodname = HSTRING::from(method);
        let parametersasjson = HSTRING::from(param.to_string());
        let (tx, rx) = mpsc::channel();
        CallDevToolsProtocolMethodCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                core.CallDevToolsProtocolMethod(&methodname, &parametersasjson, &handler)?;
                Ok(())
            }),
            Box::new(move |error, result| {
                error?;
                tx.send(result).map_err(&Self::sender_error_to_win32_error)
            })
        )?;
        let result = rx.recv().map_err(&Self::receiver_error_to_win32_error)?;
        Self::end_cdp();
        let can_destroy = Self::can_destroy();
        if can_destroy {
            // Destroy要求が保留中かつウィンドウを閉じて良い状態ならDestroy要求を投げる
            Self::post_destroy_window(hwnd);
        }
        let result = serde_json::from_str::<RuntimeResult>(&result)
            .map_err(|e| core::Error::new(JSON_DESERIALIZE_FAILED, HSTRING::from(e.to_string())))?;
        result.into_result(hwnd)
    }
    fn invoke_runtime_evaluate(hwnd: HWND, expression: &str) -> WebViewResult<WebViewRemoteObject> {
        Self::invoke_devtools_protocol_method(hwnd, "Runtime.evaluate", json!({
            "expression": expression
        }))
    }
    fn execute_js_script(&self, script: &str, core: &ICoreWebView2) -> webview2_com::Result::<String> {
        let script = HSTRING::from(script);
        let (tx, rx) = mpsc::channel();
        let core2 = core.clone();
        ExecuteScriptCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                core2.ExecuteScript(&script, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error, result| {
                error?;
                tx.send(result)
                    .map_err(&Self::sender_error_to_win32_error)
            }),
        )?;
        rx.recv().map_err(Self::receiver_error_to_win32_error)
    }
    fn new_environment() -> webview2_com::Result<ICoreWebView2Environment> {
        unsafe {
            let (tx, rx) = mpsc::channel();
            CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
                Box::new(|handler| {
                    CreateCoreWebView2Environment(&handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error, environment| {
                    error?;
                    match environment {
                        Some(environment) => {
                            tx.send(environment).map_err(&Self::sender_error_to_win32_error)
                        },
                        None => Err(core::Error::from(MISSING_ENVIRONMENT)),
                    }
                })
            )?;
            rx.recv().map_err(&Self::receiver_error_to_win32_error)
        }
    }
    fn get_controller(parent: HWND, environment: &ICoreWebView2Environment) -> webview2_com::Result<ICoreWebView2Controller> {
            let (tx, rx) = mpsc::channel();
            let environment2 = environment.clone();
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| unsafe {
                    environment2.CreateCoreWebView2Controller(parent, &handler)
                        .map_err(webview2_com::Error::WindowsError)
                }),
                Box::new(move |error, controller| {
                    error?;
                    match controller {
                        Some(controller) => {
                            tx.send(controller).map_err(&Self::sender_error_to_win32_error)
                        },
                        None => Err(core::Error::from(MISSING_CONTROLLER)),
                    }
                })
            )?;
            rx.recv().map_err(&Self::receiver_error_to_win32_error)
    }
    fn init_form_result(hwnd: HWND) {
        let mut guard = WEBVIEW_RESULT.lock().unwrap();
        guard.insert(hwnd.0, Ok(FormValue::None));
    }
    fn get_form_result(hwnd: HWND) -> Option<WebViewResult<FormValue>> {
        let mut guard = WEBVIEW_RESULT.lock().unwrap();
        guard.remove(&hwnd.0)
    }
    fn set_form_value(hwnd: HWND, submit: SubmitEvent) {
        let mut guard = WEBVIEW_RESULT.lock().unwrap();
        let value = FormValue::Submit(submit.into());
        guard.insert(hwnd.0, Ok(value));
    }
    fn set_inner_error(hwnd: HWND, err: impl Into<WebViewError>) {
        let mut gaurd = WEBVIEW_RESULT.lock().unwrap();
        gaurd.insert(hwnd.0, Err(err.into()));
    }
    fn set_error_and_post_quit_message(hwnd: HWND, err: impl Into<WebViewError>) {
        Self::set_inner_error(hwnd, err);
        unsafe { wm::PostQuitMessage(1) };
    }
    // fn init(&mut self, parent: HWND) {
    //     if let Err(err) = self.init_inner(parent) {
    //         self.set_error_and_post_quit_message(parent, err);
    //     }
    // }
    fn init(&mut self, parent: HWND) -> WebViewResult<()> {
        unsafe {
            Self::init_form_result(parent);

            let environment = Self::new_environment()?;
            let controller = Self::get_controller(parent, &environment)?;
            let core = controller.CoreWebView2()?;
            self.set_web_message_received_handler(parent, &core)?;


            // 初期化
            let size = WebViewForm::get_size(parent)?;
            controller.SetBounds(size.into_rect())?;
            controller.SetIsVisible(true)?;
            // debugビルドのみDevToolsを有効化
            let settings = core.Settings()?;
            settings.SetAreDevToolsEnabled(cfg!(debug_assertions))?;
            // ウェブサイトを開く
            self.open_website(&core)?;
            // formのsubmitイベントにイベントハンドラを登録
            self.set_submit_event(&core)?;

            self.controller.replace(controller);
            self.core.replace(core);
            Ok(())
        }
    }
    fn open_website(&self, core: &ICoreWebView2) -> webview2_com::Result<()> {
        unsafe {
            let (tx, rx) = mpsc::channel();
            let handler = NavigationCompletedEventHandler::create(Box::new(move |_,_| {
                tx.send(()).map_err(&Self::sender_error_to_win32_error)
            }));
            let mut token = EventRegistrationToken::default();
            core.add_NavigationCompleted(&handler, &mut token)?;
            core.Navigate(&self.first_page)?;
            let result = wait_with_pump(rx);
            core.remove_NavigationCompleted(token)?;
            result
        }
    }
    fn set_web_message_received_handler(&mut self, hwnd: HWND, core: &ICoreWebView2) -> WebViewResult<()>{
        unsafe {
            let handler = WebMessageReceivedEventHandler::create(Box::new(
                move |_, args| {
                    if let Some(args) = args {
                        let mut buf = PWSTR(std::ptr::null_mut());
                        if args.WebMessageAsJson(&mut buf).is_ok() {
                            let json = buf.to_string().unwrap_or_default();
                            if let Ok(submit) = serde_json::from_str::<SubmitEvent>(&json) {
                                Self::invoke_event_handler(EventMessage::Submit(submit), hwnd);
                            } else if let Ok(dom) = serde_json::from_str::<DomEvent>(&json) {
                                Self::invoke_event_handler(EventMessage::Dom(dom), hwnd);
                            }
                        }
                    }
                    Ok(())
                }
            ));
            let mut token = Default::default();
            core.add_WebMessageReceived(&handler, &mut token)?;
            self.webmsg_token.replace(token);
            Ok(())
        }
    }
    fn set_submit_event(&self, core: &ICoreWebView2) -> webview2_com::Result<()> {
        let script = format!(r#"
        document.querySelectorAll('form').forEach(f => {{
            f.addEventListener('submit', event => {{
                let submit = event.submitter.name;
                let data = new FormData(event.srcElement);
                let msg = {{
                    "submit": submit,
                    "data": [...data.entries()].map(kv => {{return {{"name": kv[0], "value": kv[1]}};}})
                }};
                window.chrome.webview.postMessage(msg);
                {}
            }});
        }})"#, if self.no_submit {"event.preventDefault();"} else {""});
        self.execute_js_script(&script, core)?;
        Ok(())
    }
    fn push_event_handler(peh: PushEventHandler) -> LRESULT {
        let PushEventHandler(remote, event, func) = peh;
        let hwnd = remote.hwnd;
        let index = Self::next_dom_event_index();
        let declaration = format!(r#"
        function(target) {{
            target.addEventListener('{event}', (event) => {{
                let msg = {{
                    "index": {index},
                    "params": [
                        event.target.value,
                        event.target.name
                    ]
                }};
                window.chrome.webview.postMessage(msg);
            }})
        }}"#);
        let result = if let Some(object_id) = remote.object_id() {
            let args = vec![
                json!({"objectId": object_id}),
            ];
            let param = json!({
                "functionDeclaration": declaration,
                "objectId": object_id,
                "arguments": Value::Array(args),
                "userGesture": true,
                "awaitPromise": false,
            });
            let result = WebViewState::invoke_devtools_protocol_method(hwnd, "Runtime.callFunctionOn", param)
                .map(|_| ());
            if result.is_ok() {
                Self::push_dom_event(func);
            }
            result
        } else {
            Err(WebViewError::NotRemoteObject)
        };
        PushEventHandler::lresult(|| result)
    }
    fn invoke_event_handler(msg: EventMessage, hwnd: HWND) {
        match msg {
            EventMessage::Dom(dom) => {
                if let Err(err) = Self::handle_dom_event(dom, hwnd) {
                    use util::logging::{out_log, LogType};
                    WebViewForm::destroy(hwnd);
                    let msg = err.errror_text_with_line();
                    out_log(&msg, LogType::Error);
                    let title = UWSCRErrorTitle::RuntimeError.to_string();
                    show_message(&msg, &title, true);
                    std::process::exit(0);
                }
            },
            EventMessage::Submit(submit) => {
                Self::set_form_value(hwnd, submit);
                Self::send_submit_message(hwnd);
            },
        }

    }
    fn send_submit_message(hwnd: HWND) {
        unsafe {
            wm::SendMessageW(hwnd, WebViewForm::WM_APP_SUBMIT, None, None);
        }
    }
    fn close_on_submit() -> bool {
        Self::use_state(|state| Ok(!state.no_hide)).is_ok_and(|b| b)
    }
    fn sender_error_to_win32_error<T>(err: SendError<T>) -> core::Error {
        core::Error::new(MPSC_SENDER_ERROR, HSTRING::from(err.to_string()))
    }
    fn receiver_error_to_win32_error(err: RecvError) -> webview2_com::Error {
        let err = core::Error::new(MPSC_RECEIVER_ERROR, HSTRING::from(err.to_string()));
        webview2_com::Error::WindowsError(err)
    }
}


#[derive(Clone)]
pub struct WebViewRemoteObject {
    hwnd: HWND,
    remote: RemoteObject0,
}
impl std::fmt::Display for WebViewRemoteObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(id) = &self.remote.object_id {
            write!(f, "WebViewRemoteObject({id})")
        } else {
            match &self.remote.value {
                Some(value) => {
                    let obj = Object::from(value.clone());
                    write!(f, "{obj}")
                },
                None => write!(f, "NULL"),
            }
        }
    }
}
impl std::fmt::Debug for WebViewRemoteObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebViewRemoteObject").field("remote", &self.remote).finish()
    }
}
impl PartialEq for WebViewRemoteObject {
    fn eq(&self, other: &Self) -> bool {
        self.remote == other.remote
    }
}
impl WebViewRemoteObject {
    pub fn new(hwnd: HWND, remote: RemoteObject0) -> Self {
        Self { hwnd, remote }
    }
    fn convert_arg(obj: Object) -> WebViewResult<Value> {
        match obj {
            Object::WebViewRemoteObject(remote) => {
                match remote.remote.object_id {
                    Some(id) => Ok(json!({"objectId": id})),
                    None => Ok(json!({"value": remote.remote.value})),
                }
            },
            o => {
                let value = Value::try_from(o)
                    .map_err(|err| WebViewError::ArgConversionError(err.message.to_string()))?;
                Ok(json!({"value": value}))
            }
        }
    }
    fn convert_args(args: Vec<Object>) -> WebViewResult<Vec<Value>> {
        args.into_iter()
            .map(Self::convert_arg)
            .collect()
    }

    fn object_id(&self) -> Option<&str> {
        self.remote.object_id.as_deref()
    }
    fn call_function_on(&self, param: Value) -> WebViewResult<WebViewRemoteObject> {
        CallFunctionOn(param).send_message_with_self(self.hwnd)
    }
    fn invoke_runtime_function(&self, declaration: &str, args: Vec<Object>, user_gesture: bool, await_promise: bool) -> WebViewResult::<WebViewRemoteObject> {
        let args = Self::convert_args(args)?;
        match &self.remote.object_id {
            Some(object_id) => {
                let param = json!({
                    "functionDeclaration": declaration,
                    "objectId": object_id,
                    "arguments": Value::Array(args),
                    "userGesture": user_gesture,
                    "awaitPromise": await_promise,
                });
                self.call_function_on(param)
            },
            None => Err(WebViewError::NotRemoteObject),
        }
    }
    pub fn get_property(&self, name: &str, index: Option<&str>) -> WebViewResult<Object> {
        let declaration = match index {
            Some(index) => format!("function() {{return this.{name}[{index}];}}"),
            None => format!("function() {{return this.{name};}}"),
        };
        self.invoke_runtime_function(&declaration, vec![], false, false)
            .map(|r| r.into_object())
    }
    pub fn set_property(&self, name: &str, value: Object, index: Option<&str>) -> WebViewResult<Object> {
        let declaration = match index {
            Some(index) => format!("function(value) {{return this.{name}[{index}] = value;}}"),
            None => format!("function(value) {{return this.{name} = value;}}"),
        };
        self.invoke_runtime_function(&declaration, vec![value], false, false)
            .map(|r| r.into_object())
    }
    pub fn get_self_by_index(&self, index: &str) -> WebViewResult<Object> {
        let declaration = format!("function() {{return this[{index}];}}");
        self.invoke_runtime_function(&declaration, vec![], false, false)
            .map(|r| r.into_object())
    }
    pub fn set_self_by_index(&self, index: &str, value: Object) -> WebViewResult<Object> {
        let declaration = format!("function(value) {{return this[{index}] = value;}}");
        self.invoke_runtime_function(&declaration, vec![value], false, false)
            .map(|r| r.into_object())
    }
    pub fn invoke_method(&self, name: &str, args: Vec<Object>, await_promise: bool) -> WebViewResult<Object> {
        let declaration = format!("function(...args) {{ return this.{name}(...args); }}");
        self.invoke_runtime_function(&declaration, args, true, await_promise)
            .map(|r| r.into_object())
    }
    pub fn invoke_self_as_function(&self, args: Vec<Object>, await_promise: bool) -> WebViewResult<Object> {
        let declaration = "function(...args) { return this(...args); }".to_string();
        self.invoke_runtime_function(&declaration, args, true, await_promise)
            .map(|r| r.into_object())
    }
    fn into_object(self) -> Object {
        if self.remote.object_id.is_some() {
            Object::WebViewRemoteObject(self)
        } else {
            match self.remote.value {
                Some(value) => value.into(),
                None => Object::Empty,
            }
        }
    }

    fn as_js_iterator(&self) -> WebViewResult<Self> {
        let declaration = "function() { return [...this].values(); }";
        if self.remote.object_id.is_some() {
            self.invoke_runtime_function(declaration, vec![], false, false)
        } else {
            let err = UErrorMessage::RemoteObjectIsNotArray(self.remote.r#type.clone()).to_string();
            Err(WebViewError::RemoteObjectError(err))
        }
    }
    fn js_iterator_next(&self) -> WebViewResult<Self> {
        let declaration = "function() { return this.next(); }";
        if self.remote.object_id.is_some() {
            self.invoke_runtime_function(declaration, vec![], false, false)
        } else {
            let err = UErrorMessage::RemoteObjectIsNotArray(self.remote.r#type.clone()).to_string();
            Err(WebViewError::RemoteObjectError(err))
        }
    }
    pub fn to_object_vec(&self) -> WebViewResult<Vec<Object>> {
        let iter = self.as_js_iterator()?;
        let mut vec = vec![];
        loop {
            let next = iter.js_iterator_next()?;
            let done = next.get_property("done", None)?;
            if done.is_truthy() {
                break;
            } else {
                let value = next.get_property("value", None)?;
                vec.push(value);
            }
        }
        Ok(vec)
    }
}

pub struct DomEventHandler {
    evaluator: Evaluator,
    handlers: Vec<Function>,
}
impl DomEventHandler {
    fn new(evaluator: Evaluator) -> Self {
        Self { evaluator, handlers: vec![] }
    }
    fn len(&self) -> usize {
        self.handlers.len()
    }
    fn push(&mut self, func: Function) {
        self.handlers.push(func);
    }
    fn get(&self, index: usize) -> Option<(Evaluator, &Function)> {
        self.handlers.get(index)
            .map(|f| (self.evaluator.clone(), f))
    }
}

#[allow(unused)]
enum FormValue {
    None,
    Submit(Value),
}
impl From<FormValue> for Object {
    fn from(value: FormValue) -> Self {
        match value {
            FormValue::None => Object::Empty,
            FormValue::Submit(value) => value.into(),
        }
    }
}

trait FormMethodArg {
    fn as_string(&self, index: usize) -> WebViewResult<String>;
    fn as_bool(&self, index: usize) -> WebViewResult<bool>;
    fn _as_f64(&self, index: usize) -> WebViewResult<f64>;
    fn as_func(&self, index: usize) -> WebViewResult<Function>;
    fn as_remote(&self, index: usize) -> WebViewResult<WebViewRemoteObject>;
}

impl FormMethodArg for Vec<Object> {
    fn as_string(&self, index: usize) -> WebViewResult<String> {
        match self.get(index) {
            Some(obj) => Ok(obj.to_string()),
            None => {
                let err = UErrorMessage::BuiltinArgRequiredAt(index+1).to_string();
                Err(WebViewError::ArgumentError(err))
            },
        }
    }

    fn as_bool(&self, index: usize) -> WebViewResult<bool> {
        match self.get(index) {
            Some(obj) => Ok(obj.is_truthy()),
            None => {
                let err = UErrorMessage::BuiltinArgRequiredAt(index+1).to_string();
                Err(WebViewError::ArgumentError(err))
            },
        }
    }

    fn _as_f64(&self, index: usize) -> WebViewResult<f64> {
        match self.get(index) {
            Some(obj) => match obj.as_f64(true) {
                Some(n) => Ok(n),
                None => {
                    let err = UErrorMessage::ArgumentIsNotNumber(index+1, obj.to_string()).to_string();
                    Err(WebViewError::ArgumentError(err))
                },
            },
            None => {
                let err = UErrorMessage::BuiltinArgRequiredAt(index+1).to_string();
                Err(WebViewError::ArgumentError(err))
            },
        }
    }

    fn as_func(&self, index: usize) -> WebViewResult<Function> {
        match self.get(index) {
            Some(obj) => match obj {
                Object::Function(f) |
                Object::AnonFunc(f)=> Ok(f.clone()),
                obj => {
                    let err = UErrorMessage::ArgumentIsNotNumber(index+1, obj.to_string()).to_string();
                    Err(WebViewError::ArgumentError(err))
                },
            },
            None => {
                let err = UErrorMessage::BuiltinArgRequiredAt(index+1).to_string();
                Err(WebViewError::ArgumentError(err))
            },
        }
    }

    fn as_remote(&self, index: usize) -> WebViewResult<WebViewRemoteObject> {
        match self.get(index) {
            Some(obj) => match obj {
                Object::WebViewRemoteObject(remote)=> Ok(remote.clone()),
                obj => {
                    let err = UErrorMessage::ArgumentIsNotNumber(index+1, obj.to_string()).to_string();
                    Err(WebViewError::ArgumentError(err))
                },
            },
            None => {
                let err = UErrorMessage::BuiltinArgRequiredAt(index+1).to_string();
                Err(WebViewError::ArgumentError(err))
            },
        }
    }


}

trait IntoRect {
    fn into_rect(self) -> RECT;
}

impl IntoRect for SIZE {
    fn into_rect(self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.cx,
            bottom: self.cy,
        }
    }
}

impl RuntimeResult {
    fn into_result(self, hwnd: HWND) -> WebViewResult<WebViewRemoteObject> {
        if let Some(exception) = self.exception_details {
            Err(WebViewError::JavaScriptError(exception.to_string()))
        } else {
            let remote = WebViewRemoteObject::new(hwnd, self.result);
            Ok(remote)
        }
    }
}
trait SendMessageExt
where Self: Sized {
    const MESSAGE: u32;
    type ReturnValueType;
    fn send_message_with_self(self, hwnd: HWND) -> WebViewResult<Self::ReturnValueType>{
        unsafe {
            let ptr = Box::into_raw(Box::new(self));
            let lparam = LPARAM(ptr as _);
            let lresult = wm::SendMessageW(hwnd, Self::MESSAGE, None, lparam);
            let ptr = lresult.0 as *mut WebViewResult<Self::ReturnValueType>;
            if ptr.is_null() {
                Err(WebViewError::FailedToGetValueFromWindow)
            } else {
                let result = Box::from_raw(ptr);
                *result
            }
        }
    }
    fn send_message(hwnd: HWND) -> WebViewResult<Self::ReturnValueType>{
        unsafe {
            let lresult = wm::SendMessageW(hwnd, Self::MESSAGE, None, None);
            let ptr = lresult.0 as *mut WebViewResult<Self::ReturnValueType>;
            if ptr.is_null() {
                Err(WebViewError::FailedToGetValueFromWindow)
            } else {
                let result = Box::from_raw(ptr);
                *result
            }
        }
    }
    fn from_lparam(lparam: LPARAM) -> Self {
        unsafe {
            let ptr = lparam.0 as *mut Self;
            let this = Box::from_raw(ptr);
            *this
        }
    }
    fn lresult(f: impl FnOnce() -> WebViewResult<Self::ReturnValueType>) -> LRESULT {
        let val = f();
        let addr = Box::into_raw(Box::new(val)) as isize;
        LRESULT(addr)
    }
}
struct PushEventHandler(WebViewRemoteObject,String,Function);
impl SendMessageExt for PushEventHandler {
    const MESSAGE: u32 = WebViewForm::WM_APP_SET_EVENT;
    type ReturnValueType = ();
}
struct CallFunctionOn(Value);
impl SendMessageExt for CallFunctionOn {
    const MESSAGE: u32 = WebViewForm::WM_APP_CALL_FUNCTION_ON;
    type ReturnValueType = WebViewRemoteObject;
}
struct WebViewDocument;
impl SendMessageExt for WebViewDocument {
    const MESSAGE: u32 = WebViewForm::WM_APP_GET_DOCUMENT;
    type ReturnValueType = WebViewRemoteObject;
}



#[cfg(target_pointer_width="32")]
unsafe fn set_window_long(hwnd: HWND, nindex: wm::WINDOW_LONG_PTR_INDEX, dwnewlong: isize) -> isize {
    unsafe { wm::SetWindowLongW(hwnd, nindex, dwnewlong as i32) as isize }
}
#[cfg(target_pointer_width="32")]
unsafe fn get_window_long(hwnd: HWND, nindex: wm::WINDOW_LONG_PTR_INDEX,) -> isize {
    unsafe { wm::GetWindowLongW(hwnd, nindex) as isize }
}
#[cfg(target_pointer_width="64")]
unsafe fn set_window_long(hwnd: HWND, nindex: wm::WINDOW_LONG_PTR_INDEX, dwnewlong: isize) -> isize {
    unsafe { wm::SetWindowLongPtrW(hwnd, nindex, dwnewlong) }
}
#[cfg(target_pointer_width="64")]
unsafe fn get_window_long(hwnd: HWND, nindex: wm::WINDOW_LONG_PTR_INDEX,) -> isize {
    unsafe { wm::GetWindowLongPtrW(hwnd, nindex) }
}

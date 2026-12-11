//! UIノードの描画記述を、本体が所有するポップアップウィンドウに描く（#307）。
//!
//! 記述は検査済みの部品（行・列・枠・文字）だけで、ウィンドウの作成・位置・
//! フォーカスを奪わない表示・寿命は、ここで本体が管理する。

use std::{cell::RefCell, sync::OnceLock};

use diy_ime2_ime_host::ui::{Align, Color, Description, Element, TextSize};
use windows::Win32::{
    Foundation::{COLORREF, E_FAIL, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM},
    Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, FrameRect, GetDC,
        GetMonitorInfoW, GetTextExtentPoint32W, HDC, HFONT, InvalidateRect,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, PAINTSTRUCT, PS_SOLID, ReleaseDC,
        RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
    },
    System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
            GetWindowLongPtrW, GetWindowRect, HTTRANSPARENT, HWND_TOPMOST, MA_NOACTIVATE,
            RegisterClassExW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW,
            SetWindowPos, ShowWindow, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WNDCLASSEXW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
};
use windows_core::{PCWSTR, Result};

use crate::ModuleRef;

/// 記述の外側の余白（論理ピクセル）。
const MARGIN: i32 = 6;
const NORMAL_POINTS: i32 = 15;
const SMALL_POINTS: i32 = 11;

/// 文字の大きさを測る。試験では固定幅の測り方に差し替える。
pub(crate) trait Measure {
    fn text(&mut self, text: &[u16], size: TextSize, bold: bool) -> (i32, i32);
}

#[derive(Debug, PartialEq)]
pub(crate) enum Op {
    Fill {
        rect: RECT,
        color: Color,
        border: Option<Color>,
        radius: i32,
    },
    Text {
        x: i32,
        y: i32,
        text: Vec<u16>,
        color: Color,
        size: TextSize,
        bold: bool,
    },
}

/// 記述を配置し、全体の大きさと描画手順を返す。`scale` は論理ピクセルに掛ける倍率。
pub(crate) fn layout(
    description: &Description,
    scale: f32,
    measure: &mut impl Measure,
) -> ((i32, i32), Vec<Op>) {
    let px = |value: u16| (value as f32 * scale).round() as i32;
    let margin = (MARGIN as f32 * scale).round() as i32;
    let mut ops = Vec::new();
    let mut boxes = Vec::new();
    let (width, height) = measure_element(&description.content, &px, measure, &mut boxes);
    place(
        &description.content,
        margin,
        margin,
        &px,
        &mut boxes.into_iter().peekable(),
        &mut ops,
    );
    ((width + margin * 2, height + margin * 2), ops)
}

// One entry per element in preorder. Placement consumes the entries in the same
// order, moving the measured UTF-16 text directly into the drawing operation.
#[derive(Default)]
struct Measured {
    width: i32,
    height: i32,
    text: Vec<u16>,
}

fn measure_element(
    element: &Element,
    px: &impl Fn(u16) -> i32,
    measure: &mut impl Measure,
    boxes: &mut Vec<Measured>,
) -> (i32, i32) {
    let index = boxes.len();
    boxes.push(Measured::default());
    let (width, height) = match element {
        Element::Text {
            text, size, bold, ..
        } => {
            let wide = &mut boxes[index].text;
            for ch in text.chars() {
                let ch = if ch.is_control() { ' ' } else { ch };
                wide.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            }
            measure.text(wide, *size, *bold)
        }
        Element::Panel { padding, child, .. } => {
            let (width, height) = measure_element(child, px, measure, boxes);
            (width + px(*padding) * 2, height + px(*padding) * 2)
        }
        Element::Row { gap, children, .. } => {
            let mut width = 0;
            let mut height = 0;
            for (index, child) in children.iter().enumerate() {
                let (w, h) = measure_element(child, px, measure, boxes);
                width += w + if index > 0 { px(*gap) } else { 0 };
                height = height.max(h);
            }
            (width, height)
        }
        Element::Column { gap, children } => {
            let mut width = 0;
            let mut height = 0;
            for (index, child) in children.iter().enumerate() {
                let (w, h) = measure_element(child, px, measure, boxes);
                width = width.max(w);
                height += h + if index > 0 { px(*gap) } else { 0 };
            }
            (width, height)
        }
    };
    boxes[index].width = width;
    boxes[index].height = height;
    (width, height)
}

fn place(
    element: &Element,
    x: i32,
    y: i32,
    px: &impl Fn(u16) -> i32,
    boxes: &mut std::iter::Peekable<std::vec::IntoIter<Measured>>,
    ops: &mut Vec<Op>,
) {
    let bounds = boxes.next().expect("each element was measured");
    match element {
        Element::Text {
            color, size, bold, ..
        } => ops.push(Op::Text {
            x,
            y,
            text: bounds.text,
            color: *color,
            size: *size,
            bold: *bold,
        }),
        Element::Panel {
            padding,
            background,
            border,
            radius,
            child,
        } => {
            if background.is_some() || border.is_some() {
                ops.push(Op::Fill {
                    rect: RECT {
                        left: x,
                        top: y,
                        right: x + bounds.width,
                        bottom: y + bounds.height,
                    },
                    color: background.unwrap_or(Color(u32::MAX)),
                    border: *border,
                    radius: px(*radius),
                });
            }
            place(child, x + px(*padding), y + px(*padding), px, boxes, ops);
        }
        Element::Row {
            gap,
            align,
            children,
        } => {
            let mut left = x;
            for child in children {
                let child_bounds = boxes.peek().expect("each child was measured");
                let top = match align {
                    Align::Start => y,
                    Align::Center => y + (bounds.height - child_bounds.height) / 2,
                };
                let width = child_bounds.width;
                place(child, left, top, px, boxes, ops);
                left += width + px(*gap);
            }
        }
        Element::Column { gap, children } => {
            let mut top = y;
            for child in children {
                let height = boxes.peek().expect("each child was measured").height;
                place(child, x, top, px, boxes, ops);
                top += height + px(*gap);
            }
        }
    }
}

fn colorref(color: Color) -> COLORREF {
    COLORREF(color.red() as u32 | (color.green() as u32) << 8 | (color.blue() as u32) << 16)
}

struct Fonts {
    normal: HFONT,
    bold: HFONT,
    small: HFONT,
    small_bold: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Self {
        let make = |points: i32, bold: bool| unsafe {
            CreateFontW(
                -(points * dpi as i32 / 96),
                0,
                0,
                0,
                if bold { 700 } else { 400 },
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                windows_core::w!("Yu Gothic UI"),
            )
        };
        Self {
            normal: make(NORMAL_POINTS, false),
            bold: make(NORMAL_POINTS, true),
            small: make(SMALL_POINTS, false),
            small_bold: make(SMALL_POINTS, true),
        }
    }

    fn get(&self, size: TextSize, bold: bool) -> HFONT {
        match (size, bold) {
            (TextSize::Normal, false) => self.normal,
            (TextSize::Normal, true) => self.bold,
            (TextSize::Small, false) => self.small,
            (TextSize::Small, true) => self.small_bold,
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in [self.normal, self.bold, self.small, self.small_bold] {
            let _ = unsafe { DeleteObject(font) };
        }
    }
}

struct GdiMeasure<'a> {
    dc: HDC,
    fonts: &'a Fonts,
}

impl Measure for GdiMeasure<'_> {
    fn text(&mut self, text: &[u16], size: TextSize, bold: bool) -> (i32, i32) {
        let mut extent = SIZE::default();
        unsafe {
            SelectObject(self.dc, self.fonts.get(size, bold));
            let _ = GetTextExtentPoint32W(self.dc, text, &mut extent);
        }
        (extent.cx, extent.cy)
    }
}

struct Painted {
    size: (i32, i32),
    background: Color,
    border: Color,
    ops: Vec<Op>,
    fonts: Fonts,
}

/// 描画記述を表示する、フォーカスを奪わないポップアップ。
pub(crate) struct UiWindow {
    window: HWND,
    anchor: RECT,
    state: Box<RefCell<Option<Painted>>>,
    _module: ModuleRef,
}

fn module() -> Option<HMODULE> {
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(window_procedure as *const () as *const u16),
            &mut module,
        )
    }
    .ok()?;
    Some(module)
}

/// クラス名にモジュールの位置を含め、別の位置へ読み直された DLL が古い
/// ウィンドウ手続きを指す登録を使わないようにする。
fn class_name() -> Option<&'static [u16]> {
    static CLASS: OnceLock<Option<Vec<u16>>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let module = module()?;
            let name: Vec<u16> = format!("DIYIMEUiPopup{:x}", module.0 as usize)
                .encode_utf16()
                .chain([0])
                .collect();
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(window_procedure),
                hInstance: HINSTANCE(module.0),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassExW(&class) };
            // 既に同じモジュール位置で登録済みなら、同じ手続きを指すので使える。
            (atom != 0
                || unsafe { windows::Win32::Foundation::GetLastError() }
                    == windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS)
                .then_some(name)
        })
        .as_deref()
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(window, &mut paint) };
            let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) }
                as *const RefCell<Option<Painted>>;
            if !state.is_null()
                && let Ok(state) = unsafe { &*state }.try_borrow()
                && let Some(painted) = state.as_ref()
            {
                draw(dc, painted);
            }
            let _ = unsafe { EndPaint(window, &paint) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn draw(target: HDC, painted: &Painted) {
    let (width, height) = painted.size;
    unsafe {
        let dc = CreateCompatibleDC(target);
        let bitmap = CreateCompatibleBitmap(target, width, height);
        let previous = SelectObject(dc, bitmap);
        let whole = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let background = CreateSolidBrush(colorref(painted.background));
        FillRect(dc, &whole, background);
        let _ = DeleteObject(background);
        let border = CreateSolidBrush(colorref(painted.border));
        FrameRect(dc, &whole, border);
        let _ = DeleteObject(border);
        SetBkMode(dc, TRANSPARENT);
        for op in &painted.ops {
            match op {
                Op::Fill {
                    rect,
                    color,
                    border,
                    radius,
                } => {
                    let fill = if color.0 == u32::MAX {
                        painted.background
                    } else {
                        *color
                    };
                    let brush = CreateSolidBrush(colorref(fill));
                    let pen = CreatePen(PS_SOLID, 1, colorref(border.unwrap_or(fill)));
                    let old_brush = SelectObject(dc, brush);
                    let old_pen = SelectObject(dc, pen);
                    let _ = RoundRect(
                        dc,
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom,
                        radius * 2,
                        radius * 2,
                    );
                    SelectObject(dc, old_brush);
                    SelectObject(dc, old_pen);
                    let _ = DeleteObject(brush);
                    let _ = DeleteObject(pen);
                }
                Op::Text {
                    x,
                    y,
                    text,
                    color,
                    size,
                    bold,
                } => {
                    SelectObject(dc, painted.fonts.get(*size, *bold));
                    SetTextColor(dc, colorref(*color));
                    let _ = TextOutW(dc, *x, *y, text);
                }
            }
        }
        let _ = BitBlt(target, 0, 0, width, height, dc, 0, 0, SRCCOPY);
        SelectObject(dc, previous);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
    }
}

impl UiWindow {
    /// `anchor` は入力中の範囲の画面座標。取得できない場合は所有ウィンドウを使う。
    pub(crate) fn open(owner: HWND, anchor: Option<RECT>) -> Result<Self> {
        if owner.is_invalid() {
            return Err(E_FAIL.into());
        }
        let anchor = match anchor {
            Some(anchor) => anchor,
            None => {
                let mut rectangle = RECT::default();
                unsafe { GetWindowRect(owner, &mut rectangle)? };
                rectangle
            }
        };
        let class = class_name().ok_or(E_FAIL)?;
        let module = module().ok_or(E_FAIL)?;
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner,
                None,
                HINSTANCE(module.0),
                None,
            )?
        };
        let state = Box::new(RefCell::new(None));
        unsafe {
            SetWindowLongPtrW(
                window,
                GWLP_USERDATA,
                &*state as *const RefCell<Option<Painted>> as isize,
            )
        };
        Ok(Self {
            window,
            anchor,
            state,
            _module: ModuleRef::new(),
        })
    }

    /// 記述を検査して配置し、入力位置の下（入らなければ上）に表示する。
    pub(crate) fn show(&self, description: &Description) -> Result<()> {
        description.validate().map_err(|_| E_FAIL)?;
        let dpi = match unsafe { GetDpiForWindow(self.window) } {
            0 => 96,
            dpi => dpi,
        };
        let fonts = Fonts::new(dpi);
        let dc = unsafe { GetDC(self.window) };
        let (size, ops) = layout(
            description,
            dpi as f32 / 96.0,
            &mut GdiMeasure { dc, fonts: &fonts },
        );
        unsafe { ReleaseDC(self.window, dc) };
        let (width, height) = size;
        let mut monitor = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe {
            GetMonitorInfoW(
                MonitorFromRect(&self.anchor, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
        }
        .as_bool()
        {
            monitor.rcWork
        } else {
            RECT {
                left: i32::MIN / 2,
                top: i32::MIN / 2,
                right: i32::MAX / 2,
                bottom: i32::MAX / 2,
            }
        };
        let x = self.anchor.left.min(work.right - width).max(work.left);
        let below = self.anchor.bottom + 2;
        let y = if below + height <= work.bottom {
            below
        } else {
            (self.anchor.top - height - 2).max(work.top)
        };
        self.state.replace(Some(Painted {
            size,
            background: description.background,
            border: description.border,
            ops,
            fonts,
        }));
        unsafe {
            SetWindowPos(
                self.window,
                HWND_TOPMOST,
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            let _ = InvalidateRect(self.window, None, false);
        }
        Ok(())
    }

    pub(crate) fn hide(&self) {
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
    }
}

impl Drop for UiWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.window);
        }
    }
}

/// 画面に出さずに描いた画素（上から下、BGRA）。見た目の確認用。
#[cfg(test)]
pub(crate) fn render_pixels(description: &Description, dpi: u32) -> (i32, i32, Vec<u8>) {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS,
    };
    let fonts = Fonts::new(dpi);
    unsafe {
        let dc = CreateCompatibleDC(None);
        let (size, ops) = layout(
            description,
            dpi as f32 / 96.0,
            &mut GdiMeasure { dc, fonts: &fonts },
        );
        let (width, height) = size;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap =
            CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB section");
        let previous = SelectObject(dc, bitmap);
        let painted = Painted {
            size,
            background: description.background,
            border: description.border,
            ops,
            fonts,
        };
        draw(dc, &painted);
        let pixels =
            std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize).to_vec();
        SelectObject(dc, previous);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(dc);
        (width, height, pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diy_ime2_ime_host::ui::{View, describe};
    use diy_ime2_runtime::graph::ImeOutputUi;

    /// 1文字を 10×20（小さい文字は 6×12）として測る。
    struct Fixed;
    impl Measure for Fixed {
        fn text(&mut self, text: &[u16], size: TextSize, _: bool) -> (i32, i32) {
            let count = char::decode_utf16(text.iter().copied()).count() as i32;
            match size {
                TextSize::Normal => (count * 10, 20),
                TextSize::Small => (count * 6, 12),
            }
        }
    }

    fn texts(ops: &[Op]) -> Vec<(i32, i32, String)> {
        ops.iter()
            .filter_map(|op| match op {
                Op::Text { x, y, text, .. } => Some((*x, *y, String::from_utf16_lossy(text))),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn candidate_page_measures_each_drawn_label_once() {
        struct Counter(usize);
        impl Measure for Counter {
            fn text(&mut self, text: &[u16], size: TextSize, bold: bool) -> (i32, i32) {
                self.0 += 1;
                Fixed.text(text, size, bold)
            }
        }
        let items = vec!["日本語😀".to_string(); 9];
        let view = View::Candidates {
            items: &items,
            selected: 4,
            page_start: 0,
            page_end: 8,
            page: 0,
            pages: 2,
        };
        for ui in [ImeOutputUi::VerticalList, ImeOutputUi::HorizontalList] {
            let mut measure = Counter(0);
            let description = describe(ui, &view).unwrap();
            let (_, ops) = layout(&description, 1.5, &mut measure);
            let labels = texts(&ops);
            assert_eq!(labels.len(), 17); // Eight numbered candidates and the page label.
            assert_eq!(labels[9].2, items[4]);
            assert_eq!(measure.0, labels.len());
        }
    }

    #[test]
    fn vertical_and_horizontal_lists_place_candidates_down_and_across() {
        let items = vec!["本日".to_string(), "本人".to_string()];
        let view = View::Candidates {
            items: &items,
            selected: 0,
            page_start: 0,
            page_end: 2,
            page: 0,
            pages: 1,
        };
        let vertical = describe(ImeOutputUi::VerticalList, &view).unwrap();
        let (_, ops) = layout(&vertical, 1.0, &mut Fixed);
        let placed = texts(&ops);
        let first = placed.iter().find(|(_, _, text)| text == "本日").unwrap();
        let second = placed.iter().find(|(_, _, text)| text == "本人").unwrap();
        assert_eq!(first.0, second.0);
        assert!(second.1 > first.1);

        let horizontal = describe(ImeOutputUi::HorizontalList, &view).unwrap();
        let ((width, height), ops) = layout(&horizontal, 1.0, &mut Fixed);
        let placed = texts(&ops);
        let first = placed.iter().find(|(_, _, text)| text == "本日").unwrap();
        let second = placed.iter().find(|(_, _, text)| text == "本人").unwrap();
        assert_eq!(first.1, second.1);
        assert!(second.0 > first.0);
        assert!(width > height);
    }

    #[test]
    fn selected_candidate_has_a_filled_panel_and_scale_grows_the_window() {
        let items = vec!["本日".to_string(), "本人".to_string()];
        let view = View::Candidates {
            items: &items,
            selected: 1,
            page_start: 0,
            page_end: 2,
            page: 0,
            pages: 1,
        };
        let description = describe(ImeOutputUi::VerticalList, &view).unwrap();
        let (small, ops) = layout(&description, 1.0, &mut Fixed);
        assert_eq!(
            ops.iter()
                .filter(|op| matches!(op, Op::Fill { .. }))
                .count(),
            1
        );
        let (large, _) = layout(&description, 2.0, &mut Fixed);
        assert!(large.0 > small.0 && large.1 > small.1);
    }

    #[test]
    fn control_characters_are_drawn_as_spaces() {
        let description = Description {
            background: Color(0),
            border: Color(0),
            content: Element::Text {
                text: "a\r\nb".into(),
                color: Color(0xffffff),
                size: TextSize::Normal,
                bold: false,
            },
        };
        let (_, ops) = layout(&description, 1.0, &mut Fixed);
        assert_eq!(texts(&ops)[0].2, "a  b");
    }

    /// `DIY_IME_UI_PREVIEW_DIR` に、組み込みUIの描画結果を生の画素として書き出す。
    #[test]
    #[ignore = "writes preview images for manual inspection"]
    fn write_built_in_ui_previews() {
        use diy_ime2_ime_host::ui::{Segment, SegmentOption};
        let directory = std::path::PathBuf::from(
            std::env::var_os("DIY_IME_UI_PREVIEW_DIR").expect("DIY_IME_UI_PREVIEW_DIR"),
        );
        let items: Vec<String> = [
            "本日", "本人", "翻字", "凡字", "盆地", "品地", "本血", "奔馳", "本知",
        ]
        .map(String::from)
        .to_vec();
        let view = View::Candidates {
            items: &items,
            selected: 1,
            page_start: 0,
            page_end: 8,
            page: 0,
            pages: 2,
        };
        let option = |text: &str, score: f64| SegmentOption {
            text: text.into(),
            score: Some(score),
        };
        let segment = |options: Vec<SegmentOption>| Segment { options, chosen: 0 };
        let segments = vec![
            segment(vec![
                option("このように", 41.0),
                option("来", 21.0),
                option("この世", 14.0),
            ]),
            segment(vec![option("確率的に", 98.0), option("確立的に", 2.0)]),
            segment(vec![option("候補", 97.0), option("後補", 3.0)]),
            segment(vec![
                option("中を", 45.0),
                option("仲を", 38.0),
                option("なかを", 16.0),
            ]),
            segment(vec![
                option("木構造", 2.0),
                option("奇行", 61.0),
                option("聞こ", 7.0),
            ]),
        ];
        for (name, description) in [
            ("vertical", describe(ImeOutputUi::VerticalList, &view)),
            ("horizontal", describe(ImeOutputUi::HorizontalList, &view)),
            (
                "segment-tree",
                describe(ImeOutputUi::SegmentTree, &View::Segments(&segments)),
            ),
        ] {
            let (width, height, pixels) = render_pixels(&description.unwrap(), 144);
            let mut bytes = format!("{width} {height}\n").into_bytes();
            bytes.extend(pixels);
            std::fs::write(directory.join(format!("{name}.bgra")), bytes).unwrap();
        }
    }
}

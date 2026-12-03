// made by CasualArclamp
//! The SDR++ server's menu: its "draw list".
//!
//! An SDR++ server has no screen. It records the calls its source module
//! would make to draw its menu (a combo, a slider, a checkbox…) and sends the
//! record to the client, which draws it. When the user changes a widget the
//! client sends the widget's label and the new value back, and the server
//! replays its menu code with that change applied.
//!
//! The wire format and the widget list are SDR++'s (`core/src/gui/smgui.cpp`
//! and `smgui.h`, GPL-3.0, Alexandre Rouma); this is a Rust reading of them.

use decsat_core::{Error, Result};

fn menu_err(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("SDR++ server menu: {e}"))
}

// `SmGui::DrawListElemType`.
const ELEM_STEP: u8 = 0;
const ELEM_BOOL: u8 = 1;
const ELEM_INT: u8 = 2;
const ELEM_FLOAT: u8 = 3;
const ELEM_STRING: u8 = 4;

/// One entry of the list as it is on the wire.
#[derive(Debug, Clone, PartialEq)]
enum Elem {
    /// A `SmGui::DrawStep`; its arguments are the entries after it.
    Step(u8),
    Bool(bool),
    Int(i32),
    Float(f32),
    Str(String),
}

/// What a widget is set to, as [`action_bytes`] sends it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A button or a radio button was pressed.
    Pressed,
    Bool(bool),
    Int(i32),
    Float(f32),
    Text(String),
}

/// How a slider shows its number (`SmGui::FormatString`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NumberFormat {
    /// Digits after the point.
    pub decimals: usize,
    /// Whether " dB" follows the number.
    pub db: bool,
}

impl NumberFormat {
    fn from_wire(v: i32) -> NumberFormat {
        let (decimals, db) = match v {
            2 => (0, true),  // FMT_STR_INT_DB
            4 => (0, false), // FMT_STR_FLOAT_NO_DECIMAL
            5 => (1, false), // FMT_STR_FLOAT_ONE_DECIMAL
            6 => (2, false), // FMT_STR_FLOAT_TWO_DECIMAL
            7 => (3, false), // FMT_STR_FLOAT_THREE_DECIMAL
            8 => (0, true),  // FMT_STR_FLOAT_DB_NO_DECIMAL
            9 => (1, true),  // FMT_STR_FLOAT_DB_ONE_DECIMAL
            10 => (2, true), // FMT_STR_FLOAT_DB_TWO_DECIMAL
            11 => (3, true), // FMT_STR_FLOAT_DB_THREE_DECIMAL
            3 => (3, false), // FMT_STR_FLOAT_DEFAULT ("%f")
            _ => (0, false), // FMT_STR_NONE, FMT_STR_INT_DEFAULT
        };
        NumberFormat { decimals, db }
    }

    /// The number as SDR++ shows it.
    pub fn show(self, v: f64) -> String {
        let unit = if self.db { " dB" } else { "" };
        format!("{v:.*}{unit}", self.decimals)
    }
}

/// One call of the menu. Widgets that the user changes carry an `id`: Dear
/// ImGui's label, where the text after `##` is not shown ([`shown`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Widget {
    /// The next widget takes the whole width.
    FillWidth,
    /// The next widget stays on the line of the one before.
    SameLine,
    /// Widgets up to [`Widget::EndDisabled`] are greyed out.
    BeginDisabled,
    EndDisabled,
    Combo {
        id: String,
        value: i32,
        items: Vec<String>,
    },
    Button {
        id: String,
    },
    /// Start `count` columns; 1 ends them.
    Columns {
        count: i32,
    },
    NextColumn,
    RadioButton {
        id: String,
        active: bool,
    },
    BeginGroup,
    EndGroup,
    /// Text in front of the next widget, on its line.
    LeftLabel(String),
    SliderInt {
        id: String,
        value: i32,
        min: i32,
        max: i32,
        format: NumberFormat,
    },
    SliderFloat {
        id: String,
        value: f32,
        min: f32,
        max: f32,
        /// 0 for a slider without steps.
        step: f32,
        format: NumberFormat,
    },
    InputInt {
        id: String,
        value: i32,
        step: i32,
    },
    Checkbox {
        id: String,
        value: bool,
    },
    InputText {
        id: String,
        value: String,
        /// The server's buffer size: the text is shorter than this.
        capacity: usize,
    },
    Text(String),
    TextColored {
        rgba: [f32; 4],
        text: String,
    },
    /// The server asks for the popup `id` to be shown.
    OpenPopup {
        id: String,
    },
    /// Widgets up to [`Widget::EndPopup`] belong to the popup `id`.
    BeginPopup {
        id: String,
    },
    EndPopup,
    BeginTable {
        id: String,
        columns: i32,
    },
    EndTable,
    TableNextRow,
    TableSetColumn(i32),
    /// The next widget's width, pixels (negative: from the right edge).
    NextItemWidth(f32),
}

/// The part of a Dear ImGui label that is shown: what is before `##`.
pub fn shown(id: &str) -> &str {
    id.split_once("##").map_or(id, |(text, _)| text)
}

/// Reads the entries of a list one after another.
struct Cursor<'a> {
    elems: &'a [Elem],
    at: usize,
}

impl Cursor<'_> {
    fn next(&mut self) -> Result<&Elem> {
        let e = self
            .elems
            .get(self.at)
            .ok_or_else(|| menu_err("a widget has too few arguments"))?;
        self.at += 1;
        Ok(e)
    }

    fn string(&mut self) -> Result<String> {
        match self.next()? {
            Elem::Str(s) => Ok(s.clone()),
            other => Err(menu_err(format!("expected text, found {other:?}"))),
        }
    }

    fn int(&mut self) -> Result<i32> {
        match self.next()? {
            Elem::Int(v) => Ok(*v),
            other => Err(menu_err(format!("expected an integer, found {other:?}"))),
        }
    }

    fn float(&mut self) -> Result<f32> {
        match self.next()? {
            Elem::Float(v) => Ok(*v),
            other => Err(menu_err(format!("expected a float, found {other:?}"))),
        }
    }

    fn boolean(&mut self) -> Result<bool> {
        match self.next()? {
            Elem::Bool(v) => Ok(*v),
            other => Err(menu_err(format!("expected a flag, found {other:?}"))),
        }
    }
}

/// Split the bytes of a list into its entries (`DrawList::loadItem`). All
/// numbers are little-endian, as the x86 and ARM machines SDR++ runs on write
/// them.
fn elements(mut data: &[u8]) -> Result<Vec<Elem>> {
    let short = || menu_err("the list ends inside an entry");
    let mut out = Vec::new();
    while let Some((&kind, rest)) = data.split_first() {
        // Rust note: `split_at_checked` is `split_at` that returns `None`
        // instead of panicking when the slice is too short.
        let (elem, rest) = match kind {
            ELEM_STEP => {
                // The step, then its "force sync" flag (not needed here:
                // every action asks for the menu back).
                let (b, rest) = rest.split_at_checked(2).ok_or_else(short)?;
                (Elem::Step(b[0]), rest)
            }
            ELEM_BOOL => {
                let (b, rest) = rest.split_at_checked(1).ok_or_else(short)?;
                (Elem::Bool(b[0] != 0), rest)
            }
            ELEM_INT => {
                let (b, rest) = rest.split_at_checked(4).ok_or_else(short)?;
                (
                    Elem::Int(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    rest,
                )
            }
            ELEM_FLOAT => {
                let (b, rest) = rest.split_at_checked(4).ok_or_else(short)?;
                (
                    Elem::Float(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    rest,
                )
            }
            ELEM_STRING => {
                let (l, rest) = rest.split_at_checked(2).ok_or_else(short)?;
                let len = u16::from_le_bytes([l[0], l[1]]) as usize;
                let (s, rest) = rest.split_at_checked(len).ok_or_else(short)?;
                (Elem::Str(String::from_utf8_lossy(s).into_owned()), rest)
            }
            other => return Err(menu_err(format!("unknown entry type {other}"))),
        };
        out.push(elem);
        data = rest;
    }
    Ok(out)
}

/// Read a menu as the server sends it in answer to "get UI" or to an action.
/// The step numbers are `SmGui::DrawStep`; the arguments of each are in the
/// order `SmGui`'s widget functions push them.
pub fn parse(data: &[u8]) -> Result<Vec<Widget>> {
    let elems = elements(data)?;
    let mut c = Cursor {
        elems: &elems,
        at: 0,
    };
    let mut out = Vec::new();
    while c.at < elems.len() {
        let step = match c.next()? {
            Elem::Step(s) => *s,
            other => return Err(menu_err(format!("expected a widget, found {other:?}"))),
        };
        out.push(match step {
            0x00 => Widget::FillWidth,
            0x01 => Widget::SameLine,
            0x02 => Widget::BeginDisabled,
            0x03 => Widget::EndDisabled,
            0x80 => {
                let id = c.string()?;
                let value = c.int()?;
                // The items come as Dear ImGui takes them: each ended by a
                // zero byte.
                let items = c.string()?;
                let _popup_height = c.int()?;
                Widget::Combo {
                    id,
                    value,
                    items: items
                        .split_terminator('\0')
                        .map(|s| s.to_string())
                        .collect(),
                }
            }
            0x81 => {
                let id = c.string()?;
                let _size = (c.float()?, c.float()?);
                Widget::Button { id }
            }
            0x82 => {
                let count = c.int()?;
                let _id = c.string()?;
                let _border = c.boolean()?;
                Widget::Columns { count }
            }
            0x83 => Widget::NextColumn,
            0x84 => Widget::RadioButton {
                id: c.string()?,
                active: c.boolean()?,
            },
            0x85 => Widget::BeginGroup,
            0x86 => Widget::EndGroup,
            0x87 => Widget::LeftLabel(c.string()?),
            0x88 => {
                let w = Widget::SliderInt {
                    id: c.string()?,
                    value: c.int()?,
                    min: c.int()?,
                    max: c.int()?,
                    format: NumberFormat::from_wire(c.int()?),
                };
                let _flags = c.int()?;
                w
            }
            0x89 => Widget::SliderFloat {
                id: c.string()?,
                value: c.float()?,
                min: c.float()?,
                max: c.float()?,
                step: c.float()?,
                format: NumberFormat::from_wire(c.int()?),
            },
            0x8a => {
                let w = Widget::InputInt {
                    id: c.string()?,
                    value: c.int()?,
                    step: c.int()?,
                };
                let _step_fast = c.int()?;
                let _flags = c.int()?;
                w
            }
            0x8b => Widget::Checkbox {
                id: c.string()?,
                value: c.boolean()?,
            },
            0x8c => {
                let w = Widget::SliderFloat {
                    id: c.string()?,
                    value: c.float()?,
                    min: c.float()?,
                    max: c.float()?,
                    step: 0.0,
                    format: NumberFormat::from_wire(c.int()?),
                };
                let _flags = c.int()?;
                w
            }
            0x8d => {
                let w = Widget::InputText {
                    id: c.string()?,
                    value: c.string()?,
                    capacity: c.int()?.max(1) as usize,
                };
                let _flags = c.int()?;
                w
            }
            0x8e => Widget::Text(c.string()?),
            0x8f => Widget::TextColored {
                rgba: [c.float()?, c.float()?, c.float()?, c.float()?],
                text: c.string()?,
            },
            0x90 => {
                let id = c.string()?;
                let _flags = c.int()?;
                Widget::OpenPopup { id }
            }
            0x91 => {
                let id = c.string()?;
                let _flags = c.int()?;
                Widget::BeginPopup { id }
            }
            0x92 => Widget::EndPopup,
            0x93 => {
                let id = c.string()?;
                let columns = c.int()?;
                let _flags = c.int()?;
                let _size = (c.float()?, c.float()?, c.float()?);
                Widget::BeginTable { id, columns }
            }
            0x94 => Widget::EndTable,
            0x95 => {
                let _flags = c.int()?;
                let _min_height = c.float()?;
                Widget::TableNextRow
            }
            0x96 => Widget::TableSetColumn(c.int()?),
            0x97 => Widget::NextItemWidth(c.float()?),
            other => return Err(menu_err(format!("unknown widget 0x{other:02x}"))),
        });
    }
    Ok(out)
}

fn push_string(out: &mut Vec<u8>, s: &str) {
    // A string's length is 16 bits on the wire.
    let s = &s.as_bytes()[..s.len().min(u16::MAX as usize)];
    out.push(ELEM_STRING);
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s);
}

/// The body of a "UI action" command (`Client::showMenu`): whether the server
/// is to send the menu back, the widget's label, the new value.
pub fn action_bytes(id: &str, value: &Value, send_back: bool) -> Vec<u8> {
    let mut out = vec![send_back as u8];
    push_string(&mut out, id);
    match value {
        // SDR++ sends a flag for a press; the server looks at the label only.
        Value::Pressed => out.extend_from_slice(&[ELEM_BOOL, 0]),
        Value::Bool(b) => out.extend_from_slice(&[ELEM_BOOL, *b as u8]),
        Value::Int(v) => {
            out.push(ELEM_INT);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Float(v) => {
            out.push(ELEM_FLOAT);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Value::Text(s) => push_string(&mut out, s),
    }
    out
}

/// The menu as lines of text, for a terminal: every widget the user can set,
/// with its label (the name `--sdrpp-set` takes) and its value.
pub fn describe(menu: &[Widget]) -> Vec<String> {
    let mut out = Vec::new();
    let mut label = String::new();
    for w in menu {
        let line = match w {
            Widget::LeftLabel(t) => {
                label = t.clone();
                continue;
            }
            Widget::Combo { id, value, items } => {
                let list: Vec<String> = items
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{i}={s}"))
                    .collect();
                format!("{id:?} = {value}  [{}]", list.join(", "))
            }
            Widget::SliderInt {
                id,
                value,
                min,
                max,
                ..
            } => format!("{id:?} = {value}  [{min} to {max}]"),
            Widget::SliderFloat {
                id,
                value,
                min,
                max,
                ..
            } => format!("{id:?} = {value}  [{min} to {max}]"),
            Widget::InputInt { id, value, .. } => format!("{id:?} = {value}"),
            Widget::Checkbox { id, value } => format!("{id:?} = {}", *value as u8),
            Widget::InputText { id, value, .. } => format!("{id:?} = {value:?}"),
            Widget::RadioButton { id, active } => {
                format!("{id:?} (radio button{})", if *active { ", on" } else { "" })
            }
            Widget::Button { id } => format!("{id:?} (button)"),
            Widget::Text(t) | Widget::TextColored { text: t, .. } => format!("  {t}"),
            _ => continue,
        };
        if label.is_empty() {
            out.push(line);
        } else {
            out.push(format!("{line}  ({label})"));
            label.clear();
        }
    }
    out
}

/// Turn the text of a `LABEL=VALUE` setting into the value the widget `id`
/// takes, by the widget's kind. A combo takes an item's number or its text.
pub fn value_for(menu: &[Widget], id: &str, text: &str) -> Result<Value> {
    let bad = |what: &str| menu_err(format!("{id:?} takes {what}, not {text:?}"));
    for w in menu {
        match w {
            Widget::Combo { id: i, items, .. } if i == id => {
                let n = text.parse::<i32>().ok().or_else(|| {
                    items
                        .iter()
                        .position(|s| s.eq_ignore_ascii_case(text))
                        .map(|p| p as i32)
                });
                return match n {
                    Some(n) if (0..items.len() as i32).contains(&n) => Ok(Value::Int(n)),
                    _ => Err(bad(&format!("one of {items:?} or its number"))),
                };
            }
            Widget::SliderInt { id: i, .. } | Widget::InputInt { id: i, .. } if i == id => {
                return text.parse().map(Value::Int).map_err(|_| bad("an integer"));
            }
            Widget::SliderFloat { id: i, .. } if i == id => {
                return text.parse().map(Value::Float).map_err(|_| bad("a number"));
            }
            Widget::Checkbox { id: i, .. } if i == id => {
                return match text {
                    "1" | "true" | "on" => Ok(Value::Bool(true)),
                    "0" | "false" | "off" => Ok(Value::Bool(false)),
                    _ => Err(bad("1 or 0")),
                };
            }
            Widget::InputText { id: i, .. } if i == id => {
                return Ok(Value::Text(text.to_string()));
            }
            Widget::Button { id: i } | Widget::RadioButton { id: i, .. } if i == id => {
                return Ok(Value::Pressed);
            }
            _ => {}
        }
    }
    Err(menu_err(format!("the server's menu has no widget {id:?}")))
}

/// The bytes of a list, for the tests' stand-in server (`DrawList::store`).
#[cfg(test)]
pub(crate) mod build {
    use super::*;

    #[derive(Default)]
    pub struct List(pub Vec<u8>);

    impl List {
        pub fn step(&mut self, step: u8) -> &mut Self {
            self.0.extend_from_slice(&[ELEM_STEP, step, 0]);
            self
        }
        pub fn int(&mut self, v: i32) -> &mut Self {
            self.0.push(ELEM_INT);
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        pub fn float(&mut self, v: f32) -> &mut Self {
            self.0.push(ELEM_FLOAT);
            self.0.extend_from_slice(&v.to_le_bytes());
            self
        }
        pub fn boolean(&mut self, v: bool) -> &mut Self {
            self.0.extend_from_slice(&[ELEM_BOOL, v as u8]);
            self
        }
        pub fn string(&mut self, s: &str) -> &mut Self {
            push_string(&mut self.0, s);
            self
        }
    }

    /// Read one entry back, as the server does with an action's label and
    /// value. Returns the entry and what follows it.
    pub fn read_value(data: &[u8]) -> Option<(Value, &[u8])> {
        let (&kind, rest) = data.split_first()?;
        match kind {
            ELEM_BOOL => Some((Value::Bool(*rest.first()? != 0), &rest[1..])),
            ELEM_INT => {
                let (b, rest) = rest.split_at_checked(4)?;
                Some((Value::Int(i32::from_le_bytes(b.try_into().ok()?)), rest))
            }
            ELEM_FLOAT => {
                let (b, rest) = rest.split_at_checked(4)?;
                Some((Value::Float(f32::from_le_bytes(b.try_into().ok()?)), rest))
            }
            ELEM_STRING => {
                let (l, rest) = rest.split_at_checked(2)?;
                let (s, rest) = rest.split_at_checked(u16::from_le_bytes([l[0], l[1]]) as usize)?;
                Some((Value::Text(String::from_utf8_lossy(s).into_owned()), rest))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::build::List;
    use super::*;

    #[test]
    fn a_menu_reads_back_as_widgets() {
        let mut l = List::default();
        l.step(0x00); // fill width
        l.step(0x80)
            .string("##src")
            .int(1)
            .string("File\0RTL-SDR\0")
            .int(-1);
        l.step(0x87).string("Gain");
        l.step(0x89)
            .string("##gain")
            .float(12.5)
            .float(0.0)
            .float(49.6)
            .float(0.1)
            .int(9);
        l.step(0x8b).string("Bias T##bt").boolean(true);
        l.step(0x8d)
            .string("##host")
            .string("localhost")
            .int(1024)
            .int(0);
        l.step(0x8f)
            .float(1.0)
            .float(0.0)
            .float(0.0)
            .float(1.0)
            .string("Not connected");
        let menu = parse(&l.0).unwrap();
        assert_eq!(menu.len(), 7);
        assert_eq!(
            menu[1],
            Widget::Combo {
                id: "##src".into(),
                value: 1,
                items: vec!["File".into(), "RTL-SDR".into()],
            }
        );
        assert_eq!(
            menu[3],
            Widget::SliderFloat {
                id: "##gain".into(),
                value: 12.5,
                min: 0.0,
                max: 49.6,
                step: 0.1,
                format: NumberFormat {
                    decimals: 1,
                    db: true
                },
            }
        );
        assert_eq!(shown("Bias T##bt"), "Bias T");
        assert_eq!(shown("##gain"), "");
        let text = describe(&menu).join("\n");
        assert!(
            text.contains("\"##src\" = 1  [0=File, 1=RTL-SDR]"),
            "{text}"
        );
        assert!(text.contains("(Gain)"), "{text}");
    }

    #[test]
    fn a_cut_or_wrong_list_is_refused() {
        let mut l = List::default();
        l.step(0x80).string("##src").int(1);
        assert!(parse(&l.0).is_err(), "a combo without its items");
        let mut l = List::default();
        l.step(0x8b).string("x").int(1);
        assert!(parse(&l.0).is_err(), "a checkbox with an integer");
        assert!(parse(&[ELEM_STRING, 9, 0, b'a']).is_err(), "a cut string");
        assert!(parse(&[ELEM_STEP, 0x7f, 0]).is_err(), "an unknown widget");
        assert!(parse(&[]).unwrap().is_empty());
    }

    #[test]
    fn an_action_is_the_label_and_the_value() {
        let b = action_bytes("##gain", &Value::Float(3.0), true);
        assert_eq!(b[0], 1);
        let (id, rest) = build::read_value(&b[1..]).unwrap();
        assert_eq!(id, Value::Text("##gain".into()));
        assert_eq!(build::read_value(rest).unwrap().0, Value::Float(3.0));
    }

    #[test]
    fn a_setting_takes_the_kind_of_its_widget() {
        let menu = vec![
            Widget::Combo {
                id: "##src".into(),
                value: 0,
                items: vec!["File".into(), "RTL-SDR".into()],
            },
            Widget::Checkbox {
                id: "Bias T".into(),
                value: false,
            },
        ];
        assert_eq!(value_for(&menu, "##src", "rtl-sdr").unwrap(), Value::Int(1));
        assert_eq!(value_for(&menu, "##src", "0").unwrap(), Value::Int(0));
        assert!(value_for(&menu, "##src", "7").is_err());
        assert_eq!(value_for(&menu, "Bias T", "on").unwrap(), Value::Bool(true));
        assert!(value_for(&menu, "nothing", "1").is_err());
    }
}

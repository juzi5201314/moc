//! 键盘映射与组合键输入；由 AI 操作和人工接管共用。
use super::*;

pub(super) fn shortcut_edit_command(key: &str) -> Option<&'static str> {
    match key.to_ascii_lowercase().as_str() {
        "a" => Some("selectAll"),
        "c" => Some("copy"),
        "x" => Some("cut"),
        "v" => Some("paste"),
        "z" => Some("undo"),
        "y" => Some("redo"),
        _ => None,
    }
}

pub(super) fn map_key_spec(key: &str) -> (&str, String, i64, Option<String>) {
    let (key, code, vk) = match key {
        "Enter" => ("Enter", "Enter", 13),
        "Tab" => ("Tab", "Tab", 9),
        "Escape" | "Esc" => ("Escape", "Escape", 27),
        "Backspace" => ("Backspace", "Backspace", 8),
        "Delete" => ("Delete", "Delete", 46),
        "Insert" => ("Insert", "Insert", 45),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39),
        "Home" => ("Home", "Home", 36),
        "End" => ("End", "End", 35),
        "PageUp" => ("PageUp", "PageUp", 33),
        "PageDown" => ("PageDown", "PageDown", 34),
        "Shift" => ("Shift", "ShiftLeft", 16),
        "Control" | "Ctrl" => ("Control", "ControlLeft", 17),
        "Alt" => ("Alt", "AltLeft", 18),
        "Meta" | "Cmd" => ("Meta", "MetaLeft", 91),
        "Space" | " " => (" ", "Space", 32),
        "-" => ("-", "Minus", 189),
        "=" | "+" => (key, "Equal", 187),
        "," => (key, "Comma", 188),
        "." => (key, "Period", 190),
        "/" => (key, "Slash", 191),
        ";" => (key, "Semicolon", 186),
        "'" => (key, "Quote", 222),
        "[" => (key, "BracketLeft", 219),
        "]" => (key, "BracketRight", 221),
        "\\" => (key, "Backslash", 220),
        "`" => (key, "Backquote", 192),
        other => {
            if let Some(n) = other.strip_prefix('F').and_then(|s| s.parse::<i64>().ok())
                && (1..=24).contains(&n)
            {
                return (other, other.into(), 111 + n, None);
            }
            let mut chars = other.chars();
            let first = chars.next();
            if chars.next().is_none()
                && let Some(c) = first
            {
                let code = if c.is_ascii_alphabetic() {
                    format!("Key{}", c.to_ascii_uppercase())
                } else if c.is_ascii_digit() {
                    format!("Digit{c}")
                } else {
                    String::new()
                };
                return (
                    other,
                    code,
                    if c.is_ascii() {
                        c.to_ascii_uppercase() as i64
                    } else {
                        0
                    },
                    Some(other.into()),
                );
            }
            return (other, String::new(), 0, None);
        }
    };
    let text = if key == "Enter" {
        Some("\r".into())
    } else if key.chars().count() == 1 {
        Some(key.into())
    } else {
        None
    };
    (key, code.into(), vk, text)
}

fn chord(key: &str) -> Result<(&str, i64), BrowserError> {
    let mut modifiers = 0;
    let mut rest = key;
    while let Some((prefix, suffix)) = rest.split_once('+') {
        let bit = match prefix {
            "Alt" => 1,
            "Control" | "Ctrl" => 2,
            "Meta" | "Cmd" => 4,
            "Shift" => 8,
            "ControlOrMeta" | "CmdOrCtrl" => {
                if cfg!(target_os = "macos") {
                    4
                } else {
                    2
                }
            }
            _ => break,
        };
        modifiers |= bit;
        rest = suffix;
    }
    if rest.is_empty() {
        return Err(BrowserError::InvalidArgument(
            "A key is required after modifiers".into(),
        ));
    }
    Ok((rest, modifiers))
}

impl BrowserSession {
    pub(super) async fn cdp_press_key(&self, sid: &str, spec: &str) -> Result<(), BrowserError> {
        let (key, modifiers) = chord(spec)?;
        let (key, code, vk, text) = map_key_spec(key);
        let mut down = json!({"type": "keyDown", "key": key, "code": code,
            "windowsVirtualKeyCode": vk, "modifiers": modifiers});
        if modifiers & !8 == 0
            && let Some(text) = text
        {
            down["text"] = json!(text);
        }
        if matches!(modifiers, 2 | 4)
            && let Some(command) = shortcut_edit_command(key)
        {
            down["commands"] = json!([command]);
        }
        self.cdp
            .call_session(sid, "Input.dispatchKeyEvent", down)
            .await?;
        self.cdp
            .call_session(
                sid,
                "Input.dispatchKeyEvent",
                json!({
                    "type": "keyUp", "key": key, "code": code,
                    "windowsVirtualKeyCode": vk, "modifiers": modifiers,
                }),
            )
            .await?;
        Ok(())
    }

    /// 读取当前焦点选区，交给 WebUI 写入系统剪贴板；密码框按浏览器原生行为不导出。
    #[inline(never)]
    pub fn human_copy_selection(
        &self,
        cut: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<String>, BrowserError>> {
        Box::pin(self.human_copy_selection_inner(cut))
    }

    async fn human_copy_selection_inner(&self, cut: bool) -> Result<Option<String>, BrowserError> {
        let _guard = self.action_lock.lock().await;
        if !self.human_interactive_allowed() {
            return Err(BrowserError::HumanControlled);
        }
        let tab = self.resolve_tab(None)?;
        let root = self.root_frame(&tab.target_id).await?;
        let mut contexts = vec![(root.sid, root.context_id)];
        let subs: Vec<String> = self
            .sub_targets
            .lock()
            .values()
            .filter(|sub| {
                sub.target_type == "iframe"
                    && (sub.parent_tab_cdp_sid.is_none()
                        || sub.parent_tab_cdp_sid.as_deref() == Some(&tab.cdp_session_id))
            })
            .map(|sub| sub.cdp_session_id.clone())
            .collect();
        for sid in subs {
            if let Ok(context) = self.ensure_oopif_isolated_world(&sid).await {
                contexts.push((sid, context));
            }
        }
        for (sid, context) in contexts {
            let value = self
                .call_agent_on_context(&sid, context, "selectedText", json!([]), false, None)
                .await?;
            if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
                if cut {
                    self.cdp_press_key(&tab.cdp_session_id, "Control+x").await?;
                }
                return Ok(Some(text.to_owned()));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chords_preserve_plus_and_modifier_bits() {
        assert_eq!(chord("Control+Shift+Enter").unwrap(), ("Enter", 10));
        assert_eq!(chord("Control++").unwrap(), ("+", 2));
        assert_eq!(map_key_spec("Enter").3.as_deref(), Some("\r"));
        assert_eq!(map_key_spec("7").1, "Digit7");
        assert_eq!(map_key_spec("F12").2, 123);
        assert!(chord("Control+").is_err());
        let expected_mod = if cfg!(target_os = "macos") { 4 } else { 2 };
        assert_eq!(chord("ControlOrMeta+k").unwrap(), ("k", expected_mod));
        assert_eq!(chord("CmdOrCtrl+a").unwrap(), ("a", expected_mod));
    }
}

//! 在当前文档中同步角色与组合引用，不改继承层。

use super::*;

impl SettingsPanel {
    pub(super) fn rewrite_references(
        &mut self,
        rewrite: impl Fn(&[String], &str) -> Option<String>,
    ) -> usize {
        let mut count = 0;
        for (_, segments) in MODEL_REF_PATHS {
            let path: Vec<_> = segments.iter().map(|s| (*s).to_owned()).collect();
            if let Some(data) = &self.data
                && let Some(current) = get(&data.document, &path).and_then(Value::as_str)
                && let Some(next) = rewrite(&path, current)
            {
                self.set_value(&path, json!(next));
                count += 1;
            }
        }
        count
    }

    pub(in crate::settings) fn rename_provider(
        &mut self,
        old: &str,
        new: &str,
    ) -> anyhow::Result<()> {
        let path = ["providers".into(), old.to_owned()];
        let source = self
            .data
            .as_ref()
            .filter(|data| get(&data.inherited, &path).is_none())
            .and_then(|data| get(&data.document, &path))
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("{}", t!("tui.providers.rename_provider_scope")))?;
        self.remove_value(&path);
        self.set_value(&["providers".into(), new.to_owned()], source);
        let prefix = format!("{old}/");
        let replace = |value: &str| value.strip_prefix(&prefix).map(|id| format!("{new}/{id}"));
        self.rewrite_references(|_, value| {
            if let Some(pair) = value.strip_prefix(moc_shared::FUSION_PREFIX) {
                let (lead, side) = pair.split_once('+')?;
                let (a, b) = (replace(lead), replace(side));
                return (a.is_some() || b.is_some()).then(|| {
                    format!(
                        "{}{}+{}",
                        moc_shared::FUSION_PREFIX,
                        a.as_deref().unwrap_or(lead),
                        b.as_deref().unwrap_or(side)
                    )
                });
            }
            replace(value)
        });
        self.providers.cursor = self
            .provider_ids()
            .iter()
            .position(|id| id == new)
            .unwrap_or_default();
        Ok(())
    }
}

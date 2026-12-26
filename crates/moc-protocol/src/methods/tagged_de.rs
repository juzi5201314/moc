//! 内部/相邻标签枚举的零 `ContentDeserializer` 反序列化辅助。
//!
//! `#[derive(Deserialize)]` 对 `#[serde(tag = "...")]` 会为所有可达嵌套 DTO 额外生成
//! 一整套 `serde::private::de::ContentDeserializer` 单态化代码（约占 `moc-protocol` 代码体积的 35%）。
//! 通过先解码为 `serde_json::Map<String, Value>` 再在非泛型函数里按标签字段分发，
//! 直接复用已有的 `serde_json::Value` 反序列化实现；线格式、`deny_unknown_fields` 语义与
//! `schemars::JsonSchema` 保持完全一致。

use serde::de::{self, DeserializeOwned};
use serde_json::{Map, Value};

#[inline(never)]
pub(crate) fn deserialize_object_and_tag<'de, D: de::Deserializer<'de>>(
    deserializer: D,
    tag_key: &'static str,
) -> Result<(String, Map<String, Value>), D::Error> {
    let mut map = <Map<String, Value> as serde::Deserialize>::deserialize(deserializer)?;
    let Some(tag_value) = map.remove(tag_key) else {
        return Err(de::Error::missing_field(tag_key));
    };
    let Value::String(tag) = tag_value else {
        return Err(de::Error::custom(format!(
            "invalid type for tag field `{tag_key}`, expected string"
        )));
    };
    Ok((tag, map))
}

#[inline]
pub(crate) fn take_required<T: DeserializeOwned>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> serde_json::Result<T> {
    match map.remove(field) {
        Some(value) => serde_json::from_value(value),
        None => Err(de::Error::missing_field(field)),
    }
}

#[inline]
pub(crate) fn take_default<T: DeserializeOwned + Default>(
    map: &mut Map<String, Value>,
    field: &'static str,
) -> serde_json::Result<T> {
    match map.remove(field) {
        Some(value) => serde_json::from_value(value),
        None => Ok(T::default()),
    }
}

#[inline(never)]
pub(crate) fn ensure_empty(
    map: &Map<String, Value>,
    expected: &'static [&'static str],
) -> serde_json::Result<()> {
    if let Some(unknown) = map.keys().next() {
        return Err(de::Error::unknown_field(unknown, expected));
    }
    Ok(())
}

#[inline(never)]
pub(crate) fn unknown_variant(tag: &str, expected: &'static [&'static str]) -> serde_json::Error {
    de::Error::unknown_variant(tag, expected)
}

macro_rules! take_tagged_field {
    ($map:ident, $field:ident, req) => {
        crate::methods::tagged_de::take_required(&mut $map, stringify!($field))?
    };
    ($map:ident, $field:ident, opt) => {
        crate::methods::tagged_de::take_default(&mut $map, stringify!($field))?
    };
}
pub(crate) use take_tagged_field;

macro_rules! check_tagged_unknown {
    ($map:ident, true, $expected:expr) => {
        crate::methods::tagged_de::ensure_empty(&$map, $expected)?;
    };
    ($map:ident, false, $expected:expr) => {};
}
pub(crate) use check_tagged_unknown;

macro_rules! impl_tagged_variant {
    ($self_ty:ident, $variant:ident, $map:ident, $deny:tt) => {{
        crate::methods::tagged_de::check_tagged_unknown!($map, $deny, &[]);
        Ok($self_ty::$variant)
    }};
    ($self_ty:ident, $variant:ident, $map:ident, $deny:tt; $( $field:ident : $kind:ident ),+ ) => {{
        $(
            let $field = crate::methods::tagged_de::take_tagged_field!($map, $field, $kind);
        )+
        crate::methods::tagged_de::check_tagged_unknown!(
            $map,
            $deny,
            &[ $( stringify!($field) ),+ ]
        );
        Ok($self_ty::$variant { $( $field ),+ })
    }};
}
pub(crate) use impl_tagged_variant;

/// 为内部标签枚举（`#[serde(tag = "...")]`）实现无 `ContentDeserializer` 的 `Deserialize`。
macro_rules! impl_tagged_deserialize {
    (
        $ty:ty,
        tag = $tag_key:literal,
        deny_unknown = $deny:tt,
        variants = [
            $(
                $tag_str:literal => $variant:ident $( { $( $field:ident : $kind:ident ),* $(,)? } )?
            ),* $(,)?
        ]
    ) => {
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let (tag, map) =
                    crate::methods::tagged_de::deserialize_object_and_tag(deserializer, $tag_key)?;
                Self::__deserialize_tagged(&tag, map).map_err(serde::de::Error::custom)
            }
        }

        impl $ty {
            #[inline(never)]
            fn __deserialize_tagged(
                tag: &str,
                #[allow(unused_mut)] mut map: serde_json::Map<String, serde_json::Value>,
            ) -> serde_json::Result<Self> {
                const VARIANTS: &[&str] = &[ $( $tag_str ),* ];
                match tag {
                    $(
                        $tag_str => crate::methods::tagged_de::impl_tagged_variant!(
                            Self, $variant, map, $deny $( ; $( $field : $kind ),* )?
                        ),
                    )*
                    other => Err(crate::methods::tagged_de::unknown_variant(other, VARIANTS)),
                }
            }
        }
    };
}
pub(crate) use impl_tagged_deserialize;

macro_rules! impl_adjacent_variant {
    ($self_ty:ident, $variant:ident, $map:ident, $content_key:literal) => {
        Ok($self_ty::$variant)
    };
    ($self_ty:ident, $variant:ident, $map:ident, $content_key:literal; tuple) => {{
        let value = crate::methods::tagged_de::take_required(&mut $map, $content_key)?;
        Ok($self_ty::$variant(value))
    }};
}
pub(crate) use impl_adjacent_variant;

/// 为相邻标签枚举（`#[serde(tag = "...", content = "...")]`）实现无 `ContentDeserializer` 的 `Deserialize`。
macro_rules! impl_adjacent_tagged_deserialize {
    (
        $ty:ty,
        tag = $tag_key:literal,
        content = $content_key:literal,
        variants = [
            $(
                $tag_str:literal => $variant:ident $( ( $marker:ident ) )?
            ),* $(,)?
        ]
    ) => {
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let (tag, map) =
                    crate::methods::tagged_de::deserialize_object_and_tag(deserializer, $tag_key)?;
                Self::__deserialize_tagged(&tag, map).map_err(serde::de::Error::custom)
            }
        }

        impl $ty {
            #[inline(never)]
            fn __deserialize_tagged(
                tag: &str,
                #[allow(unused_mut)] mut map: serde_json::Map<String, serde_json::Value>,
            ) -> serde_json::Result<Self> {
                const VARIANTS: &[&str] = &[ $( $tag_str ),* ];
                match tag {
                    $(
                        $tag_str => crate::methods::tagged_de::impl_adjacent_variant!(
                            Self, $variant, map, $content_key $( ; $marker )?
                        ),
                    )*
                    other => Err(crate::methods::tagged_de::unknown_variant(other, VARIANTS)),
                }
            }
        }
    };
}
pub(crate) use impl_adjacent_tagged_deserialize;

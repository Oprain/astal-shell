use serde::{Deserialize, Serialize};

pub const FDO_BUS: &str = "org.freedesktop.Notifications";
pub const FDO_PATH: &str = "/org/freedesktop/Notifications";
pub const FDO_IFACE: &str = "org.freedesktop.Notifications";
pub const ASTAL_BUS: &str = "dev.astal.Notifd";
pub const ASTAL_PATH: &str = "/dev/astal/Notifd";
pub const ASTAL_IFACE: &str = "dev.astal.Notifd";

pub const CLOSED_EXPIRED: u32 = 1;
pub const CLOSED_DISMISSED: u32 = 2;
pub const CLOSED_CALL: u32 = 3;
pub const CLOSED_UNDEFINED: u32 = 4;

pub const IMAGE_EXTENSION: &str = "astalrgba";
pub const MAX_IMAGE_SIDE: u32 = 1024;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    Low = 0,
    #[default]
    Normal = 1,
    Critical = 2,
}

impl Urgency {
    pub fn from_byte(b: u8) -> Self {
        match b {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationAction {
    pub key: String,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRecord {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<NotificationAction>,
    pub urgency: Urgency,
    pub category: Option<String>,
    pub desktop_entry: Option<String>,
    pub image_path: Option<String>,
    pub transient: bool,
    pub resident: bool,
    pub expire_timeout_ms: i32,
    pub created_at_unix_ms: u64,
    pub popped_up: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotifdSnapshot {
    pub dnd: bool,
    pub notifications: Vec<NotificationRecord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawImageHeader {
    pub width: u32,
    pub height: u32,
}

impl RawImageHeader {
    pub const MAGIC: &'static [u8; 4] = b"ASTL";
    pub const LEN: usize = 12;

    pub fn pixel_bytes(&self) -> Option<usize> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_IMAGE_SIDE
            || self.height > MAX_IMAGE_SIDE
        {
            return None;
        }
        (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)
    }
}

pub fn encode_rgba_cache(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(RawImageHeader::LEN + rgba.len());
    bytes.extend_from_slice(RawImageHeader::MAGIC);
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(rgba);
    bytes
}

pub fn decode_rgba_cache(bytes: &[u8]) -> Option<(u32, u32, &[u8])> {
    let (header, rgba) = bytes.split_at_checked(RawImageHeader::LEN)?;
    if &header[..4] != RawImageHeader::MAGIC {
        return None;
    }
    let header = RawImageHeader {
        width: u32::from_le_bytes(header[4..8].try_into().ok()?),
        height: u32::from_le_bytes(header[8..12].try_into().ok()?),
    };
    (header.pixel_bytes()? == rgba.len()).then_some((header.width, header.height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_cache_round_trips_and_rejects_invalid_dimensions() {
        let pixels = [1, 2, 3, 4, 5, 6, 7, 8];
        let encoded = encode_rgba_cache(2, 1, &pixels);
        assert_eq!(decode_rgba_cache(&encoded), Some((2, 1, &pixels[..])));
        assert_eq!(decode_rgba_cache(&encoded[..encoded.len() - 1]), None);
        assert_eq!(decode_rgba_cache(&encode_rgba_cache(0, 1, &[])), None);
        let huge = encode_rgba_cache(1025, 1, &vec![0; 1025 * 4]);
        assert_eq!(decode_rgba_cache(&huge), None);
        let mut wrong = encoded.clone();
        wrong[0] = b'X';
        assert_eq!(decode_rgba_cache(&wrong), None);
        assert_eq!(decode_rgba_cache(b"AST"), None);
    }

    #[test]
    fn snapshot_serializes_with_camel_case_and_lowercase_urgency() {
        let snapshot = NotifdSnapshot {
            dnd: true,
            notifications: vec![NotificationRecord {
                id: 7,
                app_name: "app".into(),
                app_icon: String::new(),
                summary: "s".into(),
                body: String::new(),
                actions: vec![],
                urgency: Urgency::Critical,
                category: None,
                desktop_entry: None,
                image_path: None,
                transient: false,
                resident: false,
                expire_timeout_ms: -1,
                created_at_unix_ms: 1,
                popped_up: true,
            }],
        };
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["notifications"][0]["appName"], "app");
        assert_eq!(json["notifications"][0]["urgency"], "critical");
        assert_eq!(json["notifications"][0]["poppedUp"], true);
        let back: NotifdSnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(back, snapshot);
        assert_eq!(Urgency::from_byte(0), Urgency::Low);
        assert_eq!(Urgency::from_byte(9), Urgency::Normal);
    }
}

//! Merging the DirectShow device list into the nokhwa (Media Foundation) one.
//!
//! Platform-neutral on purpose: the lists are plain strings, so the merge is
//! unit-tested on every OS. [`super::super::capture`] builds the two lists on
//! Windows and feeds them here; the merged order is what the camera indices in
//! the settings refer to.

/// A camera as one backend sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownCamera {
    /// The friendly name.
    pub name: String,
    /// The device's symbolic link (Media Foundation) or `DevicePath`
    /// (DirectShow), when the backend knows it. Both use the same
    /// `\\?\usb#vid_...` form, so they compare directly.
    pub path: Option<String>,
}

/// Where a merged entry comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A Media Foundation camera: capture opens it by its index in the list.
    MediaFoundation,
    /// A camera only DirectShow sees: capture opens it through the DirectShow
    /// graph. The `DevicePath` finds it again at open time; empty when the
    /// filter does not report one.
    DirectShow { path: String },
}

/// One entry of the merged list, in list order: the Media Foundation cameras
/// first (their indices do not move), then the DirectShow-only ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedCamera {
    /// What the UI shows.
    pub name: String,
    pub source: Source,
    /// For a Media Foundation entry whose DirectShow twin was merged into it:
    /// the twin's `DevicePath` (empty when it reports none). Media Foundation
    /// stops at 60 fps on many UVC cameras whose DirectShow pin offers 120, so
    /// capture can still open the twin through DirectShow when the request
    /// needs it. `None` when there is no twin.
    pub dshow_path: Option<String>,
}

/// Merges the two lists into the camera list the UI shows and the indices
/// refer to.
///
/// A DirectShow device Media Foundation already lists must not appear twice:
/// when both sides know the path, it is the deciding comparison; otherwise the
/// friendly name decides, case- and whitespace-insensitive.
#[must_use]
pub fn merge(mf: &[KnownCamera], dshow: &[KnownCamera]) -> Vec<MergedCamera> {
    let mut out: Vec<MergedCamera> = mf
        .iter()
        .map(|camera| MergedCamera {
            name: camera.name.clone(),
            source: Source::MediaFoundation,
            dshow_path: None,
        })
        .collect();
    for device in dshow {
        match mf.iter().position(|camera| same_device(camera, device)) {
            Some(i) => {
                // Listed once, but the DirectShow route stays reachable.
                if out[i].dshow_path.is_none() {
                    out[i].dshow_path = Some(device.path.clone().unwrap_or_default());
                }
            }
            None => out.push(MergedCamera {
                name: device.name.clone(),
                source: Source::DirectShow {
                    path: device.path.clone().unwrap_or_default(),
                },
                dshow_path: None,
            }),
        }
    }
    out
}

/// Whether the two lists describe the same device: the path when both sides
/// know it, else the friendly name.
fn same_device(mf: &KnownCamera, dshow: &KnownCamera) -> bool {
    match (&mf.path, &dshow.path) {
        (Some(a), Some(b)) => normalize_path(a) == normalize_path(b),
        _ => normalize(&mf.name) == normalize(&dshow.name),
    }
}

/// Case- and whitespace-insensitive, as Windows names and paths are.
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// [`normalize`], without a trailing interface-GUID suffix: Media Foundation
/// symbolic links end in `#{...}` (the device interface class) where the
/// DirectShow `DevicePath` of the same device may not, or carries another one.
fn normalize_path(s: &str) -> String {
    let n = normalize(s);
    if let Some(start) = n.rfind("#{") {
        let guid = &n[start + 2..];
        let looks_like_guid = guid.strip_suffix('}').is_some_and(|g| {
            g.len() == 36
                && g.char_indices().all(|(i, c)| match i {
                    8 | 13 | 18 | 23 => c == '-',
                    _ => c.is_ascii_hexdigit(),
                })
        });
        if looks_like_guid {
            return n[..start].to_string();
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(name: &str, path: Option<&str>) -> KnownCamera {
        KnownCamera {
            name: name.to_string(),
            path: path.map(str::to_string),
        }
    }

    #[test]
    fn a_device_both_lists_know_appears_once() {
        let mf = [camera("SV305 Pro", Some("\\\\?\\usb#vid_1234"))];
        let dshow = [camera("SV305 Pro", Some("\\\\?\\usb#vid_1234"))];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source, Source::MediaFoundation);
    }

    #[test]
    fn the_path_comparison_ignores_case_and_whitespace() {
        let mf = [camera("Anything", Some("\\\\?\\USB#vid_ABCD&pid_1234"))];
        let dshow = [camera(
            "Something else",
            Some(" \\\\?\\usb#vid_abcd&pid_1234 "),
        )];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 1, "the same symbolic link is the same device");
    }

    #[test]
    fn without_both_paths_the_name_decides() {
        // Neither side knows a path.
        let mf = [camera("HD Web Cam", None)];
        let dshow = [camera("  hd web   cam ", None)];
        assert_eq!(merge(&mf, &dshow).len(), 1);
        // Only one side knows a path: the name still decides.
        let mf = [camera("HD Web Cam", None)];
        let dshow = [camera("HD Web Cam", Some("\\\\?\\usb#vid_9999"))];
        assert_eq!(merge(&mf, &dshow).len(), 1);
        let mf = [camera("HD Web Cam", Some("\\\\?\\usb#vid_1111"))];
        let dshow = [camera("HD Web Cam", None)];
        assert_eq!(merge(&mf, &dshow).len(), 1);
    }

    #[test]
    fn different_paths_are_different_devices_even_under_one_name() {
        let mf = [camera("Web Cam", Some("\\\\?\\usb#vid_1111"))];
        let dshow = [camera("Web Cam", Some("\\\\?\\usb#vid_2222"))];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 2, "two devices, however alike they are named");
        assert_eq!(
            merged[1].source,
            Source::DirectShow {
                path: "\\\\?\\usb#vid_2222".to_string()
            }
        );
    }

    #[test]
    fn directshow_only_entries_are_kept_and_marked() {
        let mf = [camera("Built-in Camera", Some("\\\\?\\usb#vid_0001"))];
        let dshow = [
            camera("Built-in Camera", Some("\\\\?\\usb#vid_0001")),
            camera("SV305 Pro", Some("\\\\?\\usb#vid_8086&pid_0csc")),
        ];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "Built-in Camera");
        assert_eq!(merged[0].source, Source::MediaFoundation);
        assert_eq!(merged[1].name, "SV305 Pro");
        assert_eq!(
            merged[1].source,
            Source::DirectShow {
                path: "\\\\?\\usb#vid_8086&pid_0csc".to_string()
            },
            "the DirectShow-only entry is marked with its path"
        );
    }

    #[test]
    fn a_directshow_device_without_a_path_is_still_listed() {
        let mf: [KnownCamera; 0] = [];
        let dshow = [camera("Nameless Filter", None)];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].source,
            Source::DirectShow {
                path: String::new()
            }
        );
    }

    #[test]
    fn the_mf_order_does_not_move_and_empty_lists_merge() {
        let mf = [camera("A", Some("\\\\?\\a")), camera("B", Some("\\\\?\\b"))];
        let dshow = [camera("C", Some("\\\\?\\c"))];
        let merged = merge(&mf, &dshow);
        let names: Vec<&str> = merged.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "C"]);
        assert!(merge(&[], &[]).is_empty());
        assert_eq!(merge(&mf, &[]).len(), 2);
        assert_eq!(merge(&[], &dshow).len(), 1);
    }

    #[test]
    fn an_interface_guid_suffix_does_not_split_one_device() {
        let mf = [camera(
            "HD USB Camera",
            Some("\\\\?\\usb#vid_1234&pid_5678&mi_00#6&abc&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\\global"),
        )];
        let dshow = [camera(
            "HD USB Camera",
            Some("\\\\?\\usb#vid_1234&pid_5678&mi_00#6&abc&0&0000#{65E8773D-8F56-11D0-A3B9-00A0C9223196}\\global"),
        )];
        // Only a trailing suffix is stripped; this one is followed by text, so
        // the two stay different devices.
        assert_eq!(merge(&mf, &dshow).len(), 2);
        let mf = [camera(
            "HD USB Camera",
            Some(
                "\\\\?\\usb#vid_1234&pid_5678#6&abc&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}",
            ),
        )];
        let dshow = [camera(
            "HD USB Camera",
            Some("\\\\?\\USB#VID_1234&PID_5678#6&ABC&0&0000"),
        )];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 1, "the trailing GUID is ignored");
        assert_eq!(merged[0].source, Source::MediaFoundation);
    }

    #[test]
    fn a_merged_twin_keeps_its_directshow_path() {
        let mf = [camera(
            "Cam",
            Some("\\\\?\\usb#vid_1#{e5323777-f976-4f5b-9b55-b94699c46e44}"),
        )];
        let dshow = [camera("Cam", Some("\\\\?\\usb#vid_1"))];
        let merged = merge(&mf, &dshow);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].dshow_path.as_deref(), Some("\\\\?\\usb#vid_1"));
        let none = merge(&mf, &[]);
        assert_eq!(none[0].dshow_path, None);
    }

    #[test]
    fn a_non_guid_hash_suffix_is_kept() {
        assert_eq!(
            normalize_path("\\\\?\\usb#vid_1#{notaguid}"),
            "\\\\?\\usb#vid_1#{notaguid}"
        );
    }
}

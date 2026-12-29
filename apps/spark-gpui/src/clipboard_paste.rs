//! Splits native typed GPUI clipboard entries into plain text and bounded attachments.

use super::{MAX_FILES, Picked};
use gpui::{ClipboardEntry, ClipboardItem};

pub(super) fn split(item: ClipboardItem) -> (String, Vec<Picked>) {
    let cap = MAX_FILES + 1;
    let mut text = String::new();
    let mut files = Vec::new();
    for entry in item.entries {
        match entry {
            ClipboardEntry::String(s) => text.push_str(&s.text),
            ClipboardEntry::Image(img) if files.len() < cap => files.push(Picked::Image(img)),
            ClipboardEntry::ExternalPaths(paths) => {
                let take = cap.saturating_sub(files.len());
                files.extend(paths.0.into_iter().take(take).map(Picked::Path));
            }
            ClipboardEntry::Image(_) => {}
        }
    }
    (text, files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ClipboardString, ExternalPaths, Image, ImageFormat};
    use std::path::PathBuf;

    fn paths(items: impl IntoIterator<Item = &'static str>) -> ClipboardEntry {
        ClipboardEntry::ExternalPaths(ExternalPaths(
            items.into_iter().map(PathBuf::from).collect(),
        ))
    }

    fn text_entry(s: &str) -> ClipboardEntry {
        ClipboardEntry::String(ClipboardString::new(s.into()))
    }

    #[test]
    fn strings_stay_text_and_paths_only_do_not_synthesize_text() {
        let literal = "/tmp/a.txt\nfile:///tmp/b.png\n<img src='file:///tmp/c.png'>";
        let (text, files) = split(ClipboardItem::new_string(literal.into()));
        assert_eq!(text, literal);
        assert!(files.is_empty());

        let paths_only = ClipboardItem {
            entries: vec![paths(["/tmp/a.txt", "/tmp/b.txt"])],
        };
        let (text, files) = split(paths_only);
        assert!(text.is_empty());
        assert_eq!(files.len(), 2);
        assert!(matches!(&files[0], Picked::Path(p) if p == &PathBuf::from("/tmp/a.txt")));
        assert!(matches!(&files[1], Picked::Path(p) if p == &PathBuf::from("/tmp/b.txt")));
    }

    #[test]
    fn mixed_entries_preserve_order_and_keep_text_after_attachment_cap() {
        let img = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        let item = ClipboardItem {
            entries: vec![
                text_entry("Before "),
                ClipboardEntry::Image(img),
                paths(["/tmp/1.txt", "/tmp/2.txt"]),
                ClipboardEntry::Image(Image::from_bytes(ImageFormat::Webp, vec![4, 5])),
                paths(std::iter::repeat_n("/tmp/more.txt", MAX_FILES)),
                ClipboardEntry::Image(Image::from_bytes(ImageFormat::Jpeg, vec![6])),
                text_entry("after"),
            ],
        };
        let (text, files) = split(item);
        assert_eq!(text, "Before after");
        assert_eq!(files.len(), MAX_FILES + 1);
        assert!(matches!(
            &files[0],
            Picked::Image(i) if i.format == ImageFormat::Png && i.bytes == [1, 2, 3]
        ));
        assert!(matches!(&files[1], Picked::Path(p) if p == &PathBuf::from("/tmp/1.txt")));
        assert!(matches!(&files[2], Picked::Path(p) if p == &PathBuf::from("/tmp/2.txt")));
        assert!(matches!(
            &files[3],
            Picked::Image(i) if i.format == ImageFormat::Webp && i.bytes == [4, 5]
        ));
        assert!(
            matches!(&files[MAX_FILES], Picked::Path(p) if p == &PathBuf::from("/tmp/more.txt"))
        );
    }
}

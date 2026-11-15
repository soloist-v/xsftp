use zgui_ui_icons::IconData;

use crate::file_icon::FileIconKind;

const FOLDER: IconData = IconData::new("folder", 24.0, "M2 5H10L12 7H22V20H2Z");
const DISK: IconData = IconData::new("disk", 24.0, "M3 4H21V20H3Z M6 7V12H18V7Z M15 15V17H18V15Z");

// The page outline leaves room for a symbol that is legible at list-row size.
macro_rules! page_icon {
    ($name:literal, $symbol:literal) => {
        IconData::new(
            $name,
            24.0,
            concat!("M4 2H14L20 8V22H4Z M6 4V20H18V9H13V4Z ", $symbol,),
        )
    };
}

const FILE: IconData = page_icon!("file", "");
const TEXT: IconData = page_icon!("file-text", "M8 10H16V12H8Z M8 14H16V16H8Z M8 18H13V20H8Z");
const LOG: IconData = page_icon!(
    "file-log",
    "M8 10H10V12H8Z M12 10H16V12H12Z M8 14H10V16H8Z M12 14H16V16H12Z"
);
const ARCHIVE: IconData = page_icon!(
    "file-archive",
    "M9 5H11V7H9Z M11 7H13V9H11Z M9 9H11V11H9Z M11 11H13V13H11Z M9 13H11V15H9Z M9 16H14V19H9Z"
);
const PDF: IconData = page_icon!(
    "file-pdf",
    "M8 10H14L16 12V14L14 16H10V19H8Z M10 12V14H14V12Z"
);
const DOCUMENT: IconData = page_icon!(
    "file-document",
    "M8 10H13V12H8Z M8 14H16V16H8Z M8 17H16V19H8Z"
);
const FONT: IconData = page_icon!(
    "file-font",
    "M7 18L11 9H13L17 18H14.5L13.7 16H10.3L9.5 18Z M11 14H13L12 11.5Z"
);

const CODE: IconData = IconData::new(
    "file-code",
    24.0,
    "M8 6L2 11V13L8 18L9.5 16L5 12L9.5 8Z M16 6L14.5 8L19 12L14.5 16L16 18L22 13V11Z M12 5H14L12 19H10Z",
);
const CONFIG: IconData = IconData::new(
    "file-config",
    24.0,
    "M3 4H8V2H10V4H21V6H10V8H8V6H3Z M3 11H14V9H16V11H21V13H16V15H14V13H3Z M3 18H8V16H10V18H21V20H10V22H8V20H3Z",
);
const SCRIPT: IconData = IconData::new(
    "file-script",
    24.0,
    "M2 4H22V20H2Z M4 6V18H20V6Z M7 8L12 12L7 16L5.5 14.5L8.8 12L5.5 9.5Z M12 14H18V16H12Z",
);
const IMAGE: IconData = IconData::new(
    "file-image",
    24.0,
    "M2 4H22V20H2Z M4 6V18H20V6Z M5 17L10 10L13 14L15.5 12L19 17Z M14 9A1.5 1.5 0 1 0 17 9A1.5 1.5 0 1 0 14 9Z",
);
const AUDIO: IconData = IconData::new(
    "file-audio",
    24.0,
    "M9 5L21 2V16A3.5 3.5 0 1 1 18 12.5V6L12 7.5V19A3.5 3.5 0 1 1 9 15.5Z",
);
const VIDEO: IconData = IconData::new(
    "file-video",
    24.0,
    "M2 4H22V20H2Z M4 7V9H6V7Z M18 7V9H20V7Z M4 15V17H6V15Z M18 15V17H20V15Z M10 8V16L16 12Z",
);
const SPREADSHEET: IconData = IconData::new(
    "file-spreadsheet",
    24.0,
    "M3 3H21V21H3Z M5 8V11H11V8Z M13 8V11H19V8Z M5 13V16H11V13Z M13 13V16H19V13Z M5 18V19H11V18Z M13 18V19H19V18Z",
);
const PRESENTATION: IconData = IconData::new(
    "file-presentation",
    24.0,
    "M2 3H22V5H21V17H13V18L17 21L16 22L12 19L8 22L7 21L11 18V17H3V5H2Z M5 5V15H19V5Z M7 7H11V9H7Z M7 11H17V13H7Z M13 7H17V9H13Z",
);
const EXECUTABLE: IconData = IconData::new(
    "file-executable",
    24.0,
    "M2 3H22V21H2Z M4 8V19H20V8Z M5 5V6H7V5Z M9 5V6H11V5Z M9 10L16 13.5L9 17Z",
);
const DATABASE: IconData = IconData::new(
    "file-database",
    24.0,
    "M12 2C6.5 2 3 4 3 7V17C3 20 6.5 22 12 22S21 20 21 17V7C21 4 17.5 2 12 2Z \
     M12 4C16.5 4 19 5.5 19 7S16.5 10 12 10S5 8.5 5 7S7.5 4 12 4Z \
     M5 10.5V12C5 13.5 7.5 15 12 15S19 13.5 19 12V10.5C17.5 11.4 15 12 12 12S6.5 11.4 5 10.5Z \
     M5 15.5V17C5 18.5 7.5 20 12 20S19 18.5 19 17V15.5C17.5 16.4 15 17 12 17S6.5 16.4 5 15.5Z",
);

pub(super) fn glyph(kind: FileIconKind) -> IconData {
    match kind {
        FileIconKind::Folder => FOLDER,
        FileIconKind::Disk => DISK,
        FileIconKind::File => FILE,
        FileIconKind::Text => TEXT,
        FileIconKind::Code => CODE,
        FileIconKind::Config => CONFIG,
        FileIconKind::Script => SCRIPT,
        FileIconKind::Log => LOG,
        FileIconKind::Image => IMAGE,
        FileIconKind::Audio => AUDIO,
        FileIconKind::Video => VIDEO,
        FileIconKind::Archive => ARCHIVE,
        FileIconKind::Pdf => PDF,
        FileIconKind::Document => DOCUMENT,
        FileIconKind::Spreadsheet => SPREADSHEET,
        FileIconKind::Presentation => PRESENTATION,
        FileIconKind::Executable => EXECUTABLE,
        FileIconKind::Font => FONT,
        FileIconKind::Database => DATABASE,
    }
}

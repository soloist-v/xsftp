use dioxus::prelude::*;

use crate::file_icon::{kind_for, FileIconKind};

#[component]
pub fn FileIcon(name: String, is_dir: bool) -> Element {
    match kind_for(&name, is_dir) {
        FileIconKind::Folder => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                path { fill: "#E8B84A", d: "M1.5 3.2h4.6l1.4 1.6H14.5V6H1.5z" }
                path { fill: "#F6C95A", d: "M1.5 5.6h13v7.7H1.5z" }
            }
        },
        FileIconKind::Disk => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                rect { x: "1.5", y: "3", width: "13", height: "10", rx: "1.4", fill: "#90A4AE" }
                rect { x: "2.6", y: "4.4", width: "10.8", height: "5.2", rx: "0.6", fill: "#455A64" }
                circle { cx: "12", cy: "11.4", r: "0.85", fill: "#ECEFF1" }
            }
        },
        FileIconKind::File => rsx! { DocIcon { fill: "#B0BEC5", fold: "#90A4AE" } },
        FileIconKind::Text | FileIconKind::Log => rsx! {
            DocIcon { fill: "#90CAF9", fold: "#64B5F6",
                rect { x: "5", y: "7.1", width: "6", height: "1.05", rx: "0.4", fill: "#1565C0" }
                rect { x: "5", y: "9.2", width: "6", height: "1.05", rx: "0.4", fill: "#1565C0" }
                rect { x: "5", y: "11.3", width: "4.2", height: "1.05", rx: "0.4", fill: "#1565C0" }
            }
        },
        FileIconKind::Code | FileIconKind::Config => rsx! {
            DocIcon { fill: "#80CBC4", fold: "#4DB6AC",
                path {
                    fill: "none",
                    stroke: "#00695C",
                    stroke_width: "1.15",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    d: "M6.3 7.4 4.6 9.4 6.3 11.4M9.7 7.4 11.4 9.4 9.7 11.4",
                }
            }
        },
        FileIconKind::Image => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                rect { x: "1.6", y: "2.4", width: "12.8", height: "11.2", rx: "1.2", fill: "#81D4FA" }
                circle { cx: "5.4", cy: "6", r: "1.35", fill: "#FFF59D" }
                path { fill: "#66BB6A", d: "M1.6 11.4 5.5 7.8 8.6 10.4 10.8 8.6 14.4 12.3v1.3H1.6z" }
            }
        },
        FileIconKind::Audio => rsx! {
            DocIcon { fill: "#CE93D8", fold: "#BA68C8",
                circle { cx: "6.4", cy: "11.6", r: "1.45", fill: "#6A1B9A" }
                path {
                    fill: "none",
                    stroke: "#6A1B9A",
                    stroke_width: "1.15",
                    stroke_linecap: "round",
                    d: "M7.85 11.6V6.1l3.2-.7v2.15",
                }
            }
        },
        FileIconKind::Video => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                rect { x: "2", y: "2.4", width: "12", height: "11.2", rx: "1.1", fill: "#7E57C2" }
                rect { x: "2.6", y: "3.2", width: "1.1", height: "1.1", rx: "0.2", fill: "#D1C4E9" }
                rect { x: "2.6", y: "11.7", width: "1.1", height: "1.1", rx: "0.2", fill: "#D1C4E9" }
                rect { x: "12.3", y: "3.2", width: "1.1", height: "1.1", rx: "0.2", fill: "#D1C4E9" }
                rect { x: "12.3", y: "11.7", width: "1.1", height: "1.1", rx: "0.2", fill: "#D1C4E9" }
                path { fill: "#EDE7F6", d: "M6.4 5.6 11 8 6.4 10.4z" }
            }
        },
        FileIconKind::Archive => rsx! {
            DocIcon { fill: "#FFCC80", fold: "#FFB74D",
                rect { x: "7.15", y: "6.2", width: "1.7", height: "1.15", fill: "#E65100" }
                rect { x: "7.15", y: "7.7", width: "1.7", height: "1.15", fill: "#BF360C" }
                rect { x: "7.15", y: "9.2", width: "1.7", height: "1.15", fill: "#E65100" }
                rect { x: "7.15", y: "10.7", width: "1.7", height: "1.15", fill: "#BF360C" }
            }
        },
        FileIconKind::Pdf => rsx! {
            DocIcon { fill: "#EF9A9A", fold: "#E57373",
                path { fill: "#C62828", d: "M5.1 7.4h5.8v4.6H5.1z" }
                path { fill: "#FFEBEE", d: "M6.05 8.25h1.15v2.9H6.05zm1.9 0h1.9v.9h-1.9zm0 1.95h1.55v.95H7.95z" }
            }
        },
        FileIconKind::Document => rsx! {
            DocIcon { fill: "#90CAF9", fold: "#42A5F5",
                path { fill: "#1565C0", d: "M5.2 7.3h5.6v1.15H5.2zm0 2.05h5.6v1.15H5.2zm0 2.05h3.8v1.15H5.2z" }
            }
        },
        FileIconKind::Spreadsheet => rsx! {
            DocIcon { fill: "#A5D6A7", fold: "#66BB6A",
                path { fill: "#2E7D32", d: "M5.1 7.1h5.8v5.4H5.1zm1.35.9v3.6h3.1V8z" }
            }
        },
        FileIconKind::Presentation => rsx! {
            DocIcon { fill: "#FFAB91", fold: "#FF8A65",
                rect { x: "4.9", y: "7.1", width: "6.2", height: "4.3", rx: "0.4", fill: "#D84315" }
                path { fill: "#FFCCBC", d: "M7.1 8.15 10.2 9.25 7.1 10.35z" }
            }
        },
        FileIconKind::Executable | FileIconKind::Script => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                rect { x: "2", y: "2.6", width: "12", height: "10.8", rx: "1.2", fill: "#90A4AE" }
                rect { x: "2.8", y: "3.4", width: "10.4", height: "1.6", rx: "0.4", fill: "#607D8B" }
                circle { cx: "4", cy: "4.2", r: "0.4", fill: "#EF9A9A" }
                circle { cx: "5.3", cy: "4.2", r: "0.4", fill: "#FFE082" }
                path { fill: "#ECEFF1", d: "M6.6 7.4 11.1 9.6 6.6 11.8z" }
            }
        },
        FileIconKind::Font => rsx! {
            DocIcon { fill: "#9FA8DA", fold: "#7986CB",
                path { fill: "#283593", d: "M5.3 12.4 7.7 6.6h1.55l2.45 5.8h-1.5l-.45-1.15H7.2L6.75 12.4zm2.55-2.2h1.3L8.5 8.15z" }
            }
        },
        FileIconKind::Database => rsx! {
            svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
                ellipse { cx: "8", cy: "4.2", rx: "5.2", ry: "1.7", fill: "#4DD0E1" }
                path { fill: "#26C6DA", d: "M2.8 4.2v7.4c0 .95 2.33 1.7 5.2 1.7s5.2-.75 5.2-1.7V4.2c0 .95-2.33 1.7-5.2 1.7s-5.2-.75-5.2-1.7z" }
                ellipse { cx: "8", cy: "7.6", rx: "5.2", ry: "1.5", fill: "#00ACC1" }
            }
        },
    }
}

#[component]
fn DocIcon(fill: &'static str, fold: &'static str, children: Element) -> Element {
    rsx! {
        svg { class: "file-icon", view_box: "0 0 16 16", "aria-hidden": "true",
            path { fill, d: "M3.2 1.4h6.3l3.3 3.3v9.9H3.2z" }
            path { fill: fold, d: "M9.5 1.4v3.3h3.3" }
            {children}
        }
    }
}

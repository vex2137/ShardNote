pub mod canvas;
pub mod crypto;
pub mod error;
pub mod markdown;
pub mod model;
pub mod storage;

pub use canvas::{CanvasEngine, CanvasTool, CANVAS_BG_DARK, CANVAS_BG_LIGHT};
pub use crypto::{EncryptedBlob, SecretKeyBytes};
pub use error::{CoreError, Result};
pub use markdown::{
    compute_text_stats, count_markdown_tasks, extract_outline, extract_wikilinks,
    parse_markdown_blocks, rewrite_wikilinks, toggle_markdown_task_line, BacklinkEntry,
    MarkdownBlock, NoteTemplate, OutlineItem, TextStats,
};
pub use model::{
    AppConfig, Attachment, CanvasDoc, ChecklistItem, Layer, Note, NoteKind, NoteMetadata,
    PairedPeerRecord, Point, StorageMode, Stroke, StrokeTool, SyncDigest,
};
pub use storage::{sanitize_export_filename, Storage};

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
    count_markdown_tasks, extract_outline, extract_wikilinks, parse_markdown_blocks,
    toggle_markdown_task_line, BacklinkEntry, MarkdownBlock, OutlineItem,
};
pub use model::{
    AppConfig, Attachment, CanvasDoc, ChecklistItem, Layer, Note, NoteKind, NoteMetadata,
    PairedPeerRecord, Point, StorageMode, Stroke, StrokeTool, SyncDigest,
};
pub use storage::Storage;

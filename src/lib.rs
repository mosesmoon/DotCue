//! DotCue：用手機遙控 HTML 簡報和 PowerPoint 放映。
//!
//! - [`hub`]：配對中樞，簡報和手機用 6 位數配對碼會合；
//! - [`server`]：網頁伺服器（簡報檔、手機遙控頁、傳訊 API）；
//! - [`ppt`]：PowerPoint 遙控（Windows）；
//! - [`overlay`]、[`pointer`]：雷射光點與 spotlight 覆蓋層（Windows）及 HTML 簡報的指標轉接；
//! - [`tls`]：HTTPS 用的自簽憑證；
//! - [`net`]、[`qr`]：區域網路位址、允許讀取的檔案、QR Code。

pub mod hub;
pub mod net;
pub mod overlay;
pub mod pointer;
pub mod ppt;
pub mod qr;
pub mod server;
pub mod tls;

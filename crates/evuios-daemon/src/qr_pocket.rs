//! Offline ISO-18004 SVG QR Code Generator & Mobile "Phone Pocket Remote" H5 Control Page.
//!
//! Enables 100% underground-garage offline QR code rendering on the Tesla 15.4" display,
//! and serves a responsive mobile H5 control panel (`GET /pocket/<token>`) so the owner
//! never has to type long URLs, Tailscale Auth Keys, Cookies, or Repository URLs on the car screen.

use qrcodegen::{QrCode, QrCodeEcc};

/// Render any text or URL into a crisp, high-contrast SVG QR code completely offline.
pub fn render_qr_svg(payload: &str, border: i32) -> String {
    let Ok(qr) = QrCode::encode_text(payload, QrCodeEcc::Medium) else {
        return r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" fill="#fff"/></svg>"##.into();
    };
    let size = qr.size();
    let dim = size + border * 2;
    let mut path_d = String::with_capacity((size * size) as usize * 8);

    for y in 0..size {
        for x in 0..size {
            if qr.get_module(x, y) {
                let px = x + border;
                let py = y + border;
                path_d.push_str(&format!("M{px},{py}h1v1h-1z"));
            }
        }
    }

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {dim} {dim}" shape-rendering="crispEdges" width="188" height="188" style="display:block;background:#fff"><rect width="100%" height="100%" fill="#FFFFFF"/><path d="{path_d}" fill="#111214"/></svg>"##
    )
}

/// Detect the car's reachable LAN / SoftAP IPv4 address (`192.168.49.1` SoftAP or Wi-Fi/Tailscale IP)
/// so the QR code opens directly on the owner's phone.
pub fn detect_pocket_base_url(bind_port: u16) -> String {
    if let Ok(explicit) = std::env::var("EVUIOS_POCKET_BASE_URL")
        && !explicit.trim().is_empty()
    {
        return explicit.trim_end_matches('/').to_owned();
    }
    // Probe preferred non-loopback IPv4 address via UDP socket connect trick (0 packets sent)
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.168.49.2:80").is_ok()
        && let Ok(local) = sock.local_addr()
        && !local.ip().is_loopback()
    {
        return format!("http://{}:{bind_port}", local.ip());
    }
    format!("http://192.168.49.1:{bind_port}")
}

/// Constant-time token equality check for `/pocket/<token>` endpoints.
pub fn verify_pocket_token(expected: &str, candidate: &str) -> bool {
    if expected.is_empty() || expected.len() != candidate.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in expected.bytes().zip(candidate.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}


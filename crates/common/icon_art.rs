// The app icon, computed. Included by the build script and by the programs.
pub fn color(x: f32, y: f32) -> [u8; 4] {
    // Rounded tile with two overlapping screens, in unit coordinates.
    let rr = |x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, c: f32| {
        let dx = (l + c - x).max(x - (r - c)).max(0.0);
        let dy = (t + c - y).max(y - (b - c)).max(0.0);
        x >= l && x <= r && y >= t && y <= b && dx * dx + dy * dy <= c * c
    };
    if !rr(x, y, 0.02, 0.02, 0.98, 0.98, 0.2) {
        return [0; 4];
    }
    if rr(x, y, 0.44, 0.46, 0.84, 0.76, 0.05) {
        return if rr(x, y, 0.50, 0.52, 0.78, 0.70, 0.02) { [0x4f, 0xd1, 0xb0, 255] } else { [255; 4] };
    }
    if rr(x, y, 0.40, 0.42, 0.88, 0.80, 0.07) {
        return [0x16, 0x32, 0x3f, 255];
    }
    if rr(x, y, 0.14, 0.20, 0.72, 0.62, 0.06) {
        return if rr(x, y, 0.21, 0.27, 0.65, 0.55, 0.02) { [0x2c, 0x5a, 0x6e, 255] } else { [255; 4] };
    }
    if rr(x, y, 0.24, 0.68, 0.38, 0.74, 0.02) {
        return [255; 4];
    }
    [0x16, 0x32, 0x3f, 255]
}

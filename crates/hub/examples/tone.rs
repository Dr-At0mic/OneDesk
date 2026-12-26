//! Plays a quiet tone through the hub's own player: two seconds on each connected output.
use common::audio::*;

fn main() {
    let p = Player::new(Sink::Speakers);
    for (n, (id, name)) in outputs().into_iter().enumerate() {
        println!("{name}");
        set_output(&id);
        for k in 0..200u32 {
            let b: Vec<u8> = (0..480u32).flat_map(|i| {
                let v = (((k * 480 + i) as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * (1000.0 + 500.0 * n as f32)) as i16;
                let b = v.to_le_bytes();
                [b[0], b[1], b[0], b[1]]
            }).collect();
            p.push(&b);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

// 字体子集以 base64 文本入仓（推送通道只收 UTF-8），构建前解码回
// fonts/*.otf 供 Slint import 嵌入。解码产物不入仓（.gitignore）。
use std::path::Path;

fn b64_decode(input: &str) -> Vec<u8> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[*c as usize] = i as u8;
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &c in input.as_bytes() {
        if c == b'=' || c.is_ascii_whitespace() {
            continue;
        }
        let v = table[c as usize];
        assert!(v != 255, "invalid base64 in font file");
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn main() {
    for name in [
        "NotoSansSC-Regular-subset",
        "NotoSansSC-Bold-subset",
    ] {
        let src = format!("fonts/{name}.otf.base64.txt");
        let dst = format!("fonts/{name}.otf");
        println!("cargo:rerun-if-changed={src}");
        let encoded = std::fs::read_to_string(&src).expect("read font base64");
        let decoded = b64_decode(&encoded);
        if !Path::new(&dst).exists()
            || std::fs::read(&dst).map(|old| old != decoded).unwrap_or(true)
        {
            std::fs::write(&dst, decoded).expect("write decoded font");
        }
    }
    slint_build::compile("ui/main.slint").expect("slint compile");
}

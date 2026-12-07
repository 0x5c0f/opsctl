//! 十六进制 + ASCII dump 格式化（供后续 banner 展示等场景使用）。

/// 按每行 16 字节输出经典的 `offset  hex  ascii` 格式。
pub fn format_hex_dump(data: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).enumerate() {
        let offset = i * 16;
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let hex_str = hex.join(" ");
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..0x7f).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!("{offset:08x}  {hex_str:<47}  {ascii}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_short_line() {
        let dump = format_hex_dump(b"hello");
        assert!(dump.contains("68 65 6c 6c 6f"));
        assert!(dump.contains("hello"));
    }

    #[test]
    fn formats_multi_line() {
        let data: Vec<u8> = (0u8..=31).collect();
        let dump = format_hex_dump(&data);
        assert_eq!(dump.lines().count(), 2);
    }
}

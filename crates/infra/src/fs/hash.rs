//! 哈希计算与校验和解析工具。
//!
//! 提供 SHA-256 文件摘要计算、内存数据快速哈希、校验和文件内容解析等功能。
//!
//! # 功能概览
//!
//! | 函数 | 用途 |
//! |------|------|
//! | [`sha256_file`] | 异步流式计算文件的 SHA-256 摘要，内存占用恒定 |
//! | [`sha256_reader`] | 同步计算任意读取源的 SHA-256 摘要，可以中途停下 |
//! | [`sha256_hex`] | 计算内存数据的小写十六进制 SHA-256 |
//! | [`digest_to_hex`] / [`parse_sha256_hex`] | 摘要字节和十六进制字符串互相转换 |
//! | [`is_sha256_hex`] | 检查字符串是否为有效的 64 位十六进制哈希值 |
//! | [`find_sha256_in_line`] | 在文本行中查找 SHA-256 哈希值 |
//! | [`parse_sha256_from_checksum_content`] | 从校验和文件内容中解析目标文件的哈希值 |

use std::path::Path;

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::observability;

use super::FsError;

/// 计算文件的 SHA-256 摘要，无需将整个文件加载到内存中。
pub async fn sha256_file(path: impl AsRef<Path>) -> Result<[u8; 32], FsError> {
    let path = path.as_ref();
    let result = async {
        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|error| FsError::io("open file for hashing", path, error))?;
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 16 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .await
                .map_err(|error| FsError::io("read file for hashing", path, error))?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        Ok(digest.finalize().into())
    }
    .await;
    if let Err(error) = &result {
        observability::operation_failed("calculate SHA-256", path, error);
    }
    result
}

/// 同步计算读取源的 SHA-256 摘要（在阻塞线程里用）。
///
/// 每读一块之前调用 `should_stop`，返回 `true` 时放弃，返回 `Interrupted` 错误。
pub fn sha256_reader(
    mut reader: impl std::io::Read,
    should_stop: impl Fn() -> bool,
) -> std::io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        if should_stop() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "hashing stopped"));
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest.finalize().into())
}

/// 计算内存数据的小写十六进制 SHA-256 摘要。
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    let digest = Sha256::digest(data.as_ref());
    format!("{digest:x}")
}

/// 把 SHA-256 摘要字节转换为小写十六进制字符串。
///
/// 与 [`sha256_hex`] 的区别：本函数不做任何哈希运算，只做编码。
/// 对 [`sha256_file`] 的返回值应使用本函数，而不是再调用 [`sha256_hex`]
/// 二次哈希。
pub fn digest_to_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut output = String::with_capacity(64);
    for byte in digest {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

/// 把十六进制写法的 SHA-256（64 位，大小写都接受）转换成摘要字节，是
/// [`digest_to_hex`] 的反方向；不是这种写法时返回 `None`。
pub fn parse_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    if !is_sha256_hex(hex) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(digest)
}

/// 检查字符串是否为有效的 SHA256 十六进制值（64 位，大小写都接受）。
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// 在文本行中查找 SHA256 哈希值，返回标准化后的小写形式。
///
/// 以空白字符或 `=` `:` `,` `;` `(` `)` `[` `]` `{` `}` `<` `>` 分隔 token，
/// 并去除 `*` `"` `'` 等前缀/包裹字符。
pub fn find_sha256_in_line(line: &str) -> Option<String> {
    for token in line.split(|ch: char| {
        ch.is_ascii_whitespace()
            || matches!(ch, '=' | ':' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>')
    }) {
        let candidate = token.trim_matches(|ch| ch == '*' || ch == '"' || ch == '\'');
        if is_sha256_hex(candidate) {
            return Some(candidate.to_ascii_lowercase());
        }
    }

    None
}

/// 从校验和文件内容中解析目标文件的 SHA256 哈希值。
///
/// 支持标准校验和文件格式（每行 `<hash>  <filename>` 或 `*<hash>  <filename>`）。
///
/// # 解析逻辑
///
/// - 如果内容中只有一行哈希值，无论是否匹配目标名都返回该哈希。
/// - 如果存在多行，则按文件名匹配（不区分大小写）。
/// - 若未匹配到任何行，返回 `None`。
pub fn parse_sha256_from_checksum_content(content: &str, target_name: &str) -> Option<String> {
    let target_lower = target_name.to_ascii_lowercase();
    let target_file_name = Path::new(target_name)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(target_name)
        .to_ascii_lowercase();

    let mut single_hash: Option<String> = None;
    let mut hash_line_count = 0_usize;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let hash = match find_sha256_in_line(trimmed) {
            Some(value) => value,
            None => continue,
        };

        hash_line_count += 1;
        if hash_line_count == 1 {
            single_hash = Some(hash.clone());
        } else {
            single_hash = None;
        }

        let line_lower = trimmed.to_ascii_lowercase();
        if line_lower.contains(&target_lower) || line_lower.contains(&target_file_name) {
            return Some(hash);
        }
    }

    if hash_line_count == 1 {
        return single_hash;
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_known_value() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn digest_to_hex_encodes_known_digest() {
        // 这里刻意使用硬编码字面量而非 sha256_hex，避免两个函数一起出错时
        // 交叉验证仍然通过、缺陷无从暴露。
        let digest: [u8; 32] = Sha256::digest(b"abc").into();
        assert_eq!(
            digest_to_hex(&digest),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn digest_to_hex_matches_sha256_hex_for_same_input() {
        let samples: [&[u8]; 4] = [b"", b"abc", b"sealantern", &[0_u8; 1000]];
        for data in samples {
            let digest: [u8; 32] = Sha256::digest(data).into();
            assert_eq!(digest_to_hex(&digest), sha256_hex(data));
        }
    }

    #[test]
    fn digest_to_hex_is_64_lowercase_hex_chars() {
        let digest: [u8; 32] = Sha256::digest(b"sealantern").into();
        let encoded = digest_to_hex(&digest);
        assert_eq!(encoded.len(), 64);
        assert!(
            encoded
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        );
    }

    #[test]
    fn digest_to_hex_keeps_two_chars_per_byte() {
        // 高位为 0 的字节也必须输出两位，否则长度会小于 64。
        assert_eq!(digest_to_hex(&[0_u8; 32]), "0".repeat(64));
        let mut digest = [0_u8; 32];
        digest[0] = 0x0a;
        digest[31] = 0xf0;
        let encoded = digest_to_hex(&digest);
        assert!(encoded.starts_with("0a"));
        assert!(encoded.ends_with("f0"));
        assert_eq!(encoded.len(), 64);
    }

    #[test]
    fn is_sha256_hex_validates_length_and_chars() {
        assert!(is_sha256_hex(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        ));
        assert!(is_sha256_hex(&"AbC0".repeat(16)), "大小写都接受");
        assert!(!is_sha256_hex("short"));
        for hash in ["", "deadbeef", &"a".repeat(63), &"a".repeat(66)] {
            assert!(!is_sha256_hex(hash), "{hash} should be rejected");
        }
        assert!(!is_sha256_hex(
            "gggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggggg"
        )); // 'g' not hex
    }

    #[test]
    fn find_sha256_in_line_finds_valid_hash() {
        let line = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  file.zip";
        let result = find_sha256_in_line(line);
        assert_eq!(
            result.as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    #[test]
    fn find_sha256_in_line_handles_star_prefix() {
        let line = "*e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 file.zip";
        let result = find_sha256_in_line(line);
        assert_eq!(
            result.as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    #[test]
    fn parse_sha256_from_single_line_matches_target() {
        let content =
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  file.zip\n";
        let result = parse_sha256_from_checksum_content(content, "file.zip");
        assert_eq!(
            result.as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }

    #[test]
    fn parse_sha256_from_multi_line_returns_target_match() {
        let content = "\
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  other.zip
a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a  target.zip
";
        let result = parse_sha256_from_checksum_content(content, "target.zip");
        assert_eq!(
            result.as_deref(),
            Some("a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a")
        );
    }

    #[test]
    fn parse_sha256_returns_single_hash_when_no_target_match() {
        let content =
            "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a  only_one.zip\n";
        let result = parse_sha256_from_checksum_content(content, "other.zip");
        assert_eq!(
            result.as_deref(),
            Some("a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a")
        );
    }

    #[test]
    fn parse_sha256_returns_none_when_no_hash_found() {
        let content = "not a hash file content\n";
        let result = parse_sha256_from_checksum_content(content, "file.zip");
        assert!(result.is_none());
    }

    #[test]
    fn parse_sha256_returns_none_for_empty_content() {
        let result = parse_sha256_from_checksum_content("", "file.zip");
        assert!(result.is_none());
    }

    #[test]
    fn sha256_is_parsed_from_hex() {
        let hex = "42c4a0221eefa8fab57886ed71cafcf98b7a3156b2945bb5471469326cb6183f";
        assert_eq!(digest_to_hex(&parse_sha256_hex(hex).unwrap()), hex);
        assert_eq!(parse_sha256_hex(&hex.to_uppercase()).map(|d| d[0]), Some(0x42));
        assert!(parse_sha256_hex(&hex[1..]).is_none());
    }

    #[test]
    fn reader_hash_matches_and_can_stop() {
        let data = b"hello world";
        assert_eq!(digest_to_hex(&sha256_reader(&data[..], || false).unwrap()), sha256_hex(data));
        let stopped = sha256_reader(&data[..], || true).unwrap_err();
        assert_eq!(stopped.kind(), std::io::ErrorKind::Interrupted);
    }
}

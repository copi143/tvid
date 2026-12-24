use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::util::Color;

const CHUNK_SIZE: usize = 4096;
const PLACEMENT_ID: u32 = 1;

static NEXT_IMAGE_ID: AtomicU32 = AtomicU32::new(1);
static ACTIVE_IMAGE_ID: AtomicU32 = AtomicU32::new(0);

/// 生成 Kitty graphics 图像序列
pub fn format_kitty(
    buf: &mut Vec<u8>,
    data: &[Color],
    width: usize,
    height: usize,
    pitch: usize,
    display_width: usize,
    display_height: usize,
) {
    if width == 0 || height == 0 || display_width == 0 || display_height == 0 {
        return;
    }

    let mut rgb = Vec::with_capacity(width * height * 3);
    if pitch == width {
        for c in &data[..width * height] {
            rgb.extend_from_slice(&[c.r, c.g, c.b]);
        }
    } else {
        for y in 0..height {
            let row = &data[y * pitch..y * pitch + width];
            for c in row {
                rgb.extend_from_slice(&[c.r, c.g, c.b]);
            }
        }
    }

    let image_id = NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed);
    let old_image_id = ACTIVE_IMAGE_ID.swap(image_id, Ordering::SeqCst);

    let encoded = BASE64.encode(&rgb);
    let mut chunks = encoded.as_bytes().chunks(CHUNK_SIZE).peekable();
    let mut first = true;
    while let Some(chunk) = chunks.next() {
        let more = if chunks.peek().is_some() { 1 } else { 0 };
        if first {
            write!(
                buf,
                "\x1b_Ga=T,f=24,s={width},v={height},i={image_id},p={PLACEMENT_ID},c={display_width},r={display_height},z=-1,C=1,q=2,m={more};"
            )
            .unwrap();
            first = false;
        } else {
            write!(buf, "\x1b_Gm={more};").unwrap();
        }
        buf.extend_from_slice(chunk);
        buf.extend_from_slice(b"\x1b\\");
    }

    if old_image_id != 0 {
        write!(buf, "\x1b_Ga=d,d=I,i={old_image_id},q=2\x1b\\").unwrap();
    }
}

/// 删除当前 Kitty graphics 图像并释放数据
pub fn delete_kitty(buf: &mut Vec<u8>) {
    let image_id = ACTIVE_IMAGE_ID.swap(0, Ordering::SeqCst);
    if image_id != 0 {
        write!(buf, "\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\").unwrap();
    }
}

/// 删除 Kitty graphics 图像并释放数据
pub fn cleanup_kitty() {
    let mut buf = Vec::new();
    delete_kitty(&mut buf);
    let _ = crate::stdout::print_all_sync(&buf);
}

#[cfg(test)]
fn reset_state() {
    NEXT_IMAGE_ID.store(1, Ordering::SeqCst);
    ACTIVE_IMAGE_ID.store(0, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn single_chunk() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_state();
        let data = [Color::new(255, 0, 0), Color::new(0, 255, 0)];
        let mut buf = Vec::new();
        format_kitty(&mut buf, &data, 2, 1, 2, 2, 1);
        let s = String::from_utf8(buf).unwrap();
        assert!(s.starts_with(
            "\x1b_Ga=T,f=24,s=2,v=1,i=1,p=1,c=2,r=1,z=-1,C=1,q=2,m=0;"
        ));
        assert!(s.ends_with("\x1b\\"));
        let payload = s
            .split_once(';')
            .unwrap()
            .1
            .trim_end_matches("\x1b\\");
        let decoded = BASE64.decode(payload).unwrap();
        assert_eq!(decoded, vec![255, 0, 0, 0, 255, 0]);
    }

    #[test]
    fn multiple_chunks() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_state();
        let data = vec![Color::new(1, 2, 3); 2000];
        let mut buf = Vec::new();
        format_kitty(&mut buf, &data, 2000, 1, 2000, 2000, 1);
        let s = String::from_utf8(buf).unwrap();
        assert_eq!(s.matches("\x1b_G").count(), 2);
        assert!(s.contains("m=1;"));
        assert!(s.contains("m=0;"));
    }

    #[test]
    fn pitch_is_respected() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_state();
        let data = [
            Color::new(1, 2, 3),
            Color::new(4, 5, 6),
            Color::new(9, 9, 9),
            Color::new(7, 8, 9),
            Color::new(10, 11, 12),
            Color::new(9, 9, 9),
        ];
        let mut buf = Vec::new();
        format_kitty(&mut buf, &data, 2, 2, 3, 2, 2);
        let s = String::from_utf8(buf).unwrap();
        let payload = s
            .split_once(';')
            .unwrap()
            .1
            .trim_end_matches("\x1b\\");
        let decoded = BASE64.decode(payload).unwrap();
        assert_eq!(
            decoded,
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
        );
    }

    #[test]
    fn double_buffering() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_state();
        let data = [Color::new(1, 2, 3)];
        let mut first = Vec::new();
        format_kitty(&mut first, &data, 1, 1, 1, 1, 1);
        let first = String::from_utf8(first).unwrap();
        assert!(first.contains("i=1,"));
        assert!(!first.contains("a=d"));

        let mut second = Vec::new();
        format_kitty(&mut second, &data, 1, 1, 1, 1, 1);
        let second = String::from_utf8(second).unwrap();
        assert!(second.contains("i=2,"));
        assert!(second.contains("\x1b_Ga=d,d=I,i=1,q=2\x1b\\"));

        let mut cleanup = Vec::new();
        delete_kitty(&mut cleanup);
        assert_eq!(
            String::from_utf8(cleanup).unwrap(),
            "\x1b_Ga=d,d=I,i=2,q=2\x1b\\"
        );
    }
}

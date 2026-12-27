//! Демонстрация экрана и удалённое управление.
//!
//! Конвейер реализован на Windows API:
//! DXGI Desktop Duplication -> Media Foundation H.264 (аппаратный кодировщик
//! с флагами низкой задержки) -> шифрованный UDP -> декодер MF -> кадр BGRA.
//! Управление: SendInput с абсолютными координатами, только с явного
//! разрешения демонстрирующей стороны; зажатые клавиши отпускаются при
//! завершении сессии.

pub mod capture;
pub mod convert;
pub mod decode;
pub mod encode;
pub mod host;
pub mod input;
pub mod reader;
pub mod timer;
pub mod transport;
pub mod viewer;

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use std::time::Duration;

    /// Живой конвейер на рабочем столе этой машины: захват DXGI -> H.264 ->
    /// декодирование. В сеансах без активного рабочего стола тест пропускается.
    #[test]
    fn capture_encode_decode_roundtrip() {
        let mut cap = match capture::Capture::primary() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("пропуск (нет активного рабочего стола): {e}");
                return;
            }
        };
        cap.accelerate(640, 360);
        let frame = match cap.frame(1000) {
            Ok(Some(f)) => f,
            Ok(None) => {
                eprintln!("пропуск (кадр не получен)");
                return;
            }
            Err(e) => {
                eprintln!("пропуск: {e}");
                return;
            }
        };
        let (w, h) = (640usize, 360usize);
        let (nv12, bgra) = if let Some(nv12) = frame.nv12 {
            eprintln!("D3D11 Video Processor NV12");
            assert_eq!(nv12.len(), w * h * 3 / 2);
            let bgra = convert::nv12_to_bgra(&nv12, w, h, w, h);
            (nv12, bgra)
        } else {
            let bgra = convert::downscale_bgra(&frame.bgra, frame.width, frame.height, w, h);
            (convert::bgra_to_nv12(&bgra, w, h), bgra)
        };
        let (tx, rx) = crossbeam_channel::bounded(256);
        let enc = encode::Encoder::open(
            encode::EncoderConfig {
                width: w as u32,
                height: h as u32,
                fps: 30,
                bitrate: 2_000_000,
            },
            tx,
        )
        .expect("кодировщик H.264");
        eprintln!("кодировщик: {}", enc.name());
        let mut packets = Vec::new();
        let mut got_key = false;
        for i in 0..40 {
            if let Err(e) = enc.submit(&nv12, i == 0) {
                panic!("submit {i}: {e:#}");
            }
            while let Ok(p) = rx.try_recv() {
                got_key |= p.key;
                packets.push(p);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        while let Ok(p) = rx.try_recv() {
            got_key |= p.key;
            packets.push(p);
        }
        if let Some(e) = enc.last_error() {
            eprintln!("ошибка кодировщика: {e}");
        }
        assert!(got_key, "должен быть ключевой кадр");
        assert!(
            packets.len() >= 10,
            "Поток остановился после {} пакетов",
            packets.len()
        );
        let mut mean_diff = 0u64;
        for i in 1..bgra.len() / 4 {
            mean_diff += (bgra[i * 4] as i64 - bgra[(i - 1) * 4] as i64).unsigned_abs();
        }
        eprintln!(
            "сложность кадра: {} (сумма |ΔB| соседних пикселей)",
            mean_diff
        );
        let mut decoded = 0;
        let mut dec = decode::Decoder::open(w as u32, h as u32).expect("декодировщик H.264");
        for p in &packets {
            std::thread::sleep(Duration::from_millis(10));
            match dec.decode(&p.data) {
                Ok(Some(f)) => {
                    assert_eq!((f.width, f.height), (w, h));
                    assert_eq!(f.bgra.len(), w * h * 4);
                    decoded += 1;
                }
                Ok(None) => {}
                Err(e) => eprintln!("decode: {e:#}"),
            }
        }
        std::thread::sleep(Duration::from_millis(100));
        while let Some(f) = dec.drain() {
            assert_eq!((f.width, f.height), (w, h));
            decoded += 1;
        }
        eprintln!("MFT: кадров {decoded}");
        if decoded == 0 {
            let queue = reader::Queue::new();
            for p in &packets {
                queue.push(&p.data);
            }
            queue.close();
            if let Ok(rd) = reader::ReaderDecoder::open(queue) {
                while let Ok(Some(f)) = rd.read_frame() {
                    assert_eq!((f.width, f.height), (w, h));
                    decoded += 1;
                }
            }
            eprintln!("Source Reader: кадров {decoded}");
        }
        assert!(decoded >= 5, "декодер должен вернуть кадры");
        eprintln!("пакетов: {}, декодировано: {decoded}", packets.len());
    }
}

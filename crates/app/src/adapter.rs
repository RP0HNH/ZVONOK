//! The elevated process has no access to the profile or network protocol.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    net::Ipv4Addr,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::PathBuf,
};
use tokio::{
    io::AsyncReadExt,
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
};
use uuid::Uuid;

const PIN: &str = "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce";
unsafe extern "C" {
    fn zv_subnet_free(ip: *const u8) -> u32;
    fn zv_launch(args: *const u16, pid: *mut u32) -> u32;
    fn zv_verify_client(pipe: *mut c_void, pid: u32) -> bool;
    fn zv_adapter(path: *const u16, ip: *const u8, pipe: *const u16) -> u32;
}

fn checked(status: u32) -> Result<()> {
    match status {
        0 => Ok(()),
        1223 => anyhow::bail!("Установка отменена"),
        1227 => anyhow::bail!("Подсеть занята другим адаптером или VPN"),
        183 => anyhow::bail!("Адаптер уже используется"),
        code => Err(std::io::Error::from_raw_os_error(code as i32).into()),
    }
}

fn dll() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("wintun.dll"))
}
pub fn installed() -> bool {
    dll().is_ok_and(|p| p.is_file())
}

fn verify() -> Result<std::fs::File> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(dll()?)
        .context("Выберите сеть Windows в Install.bat")?;
    ensure!(
        file.metadata()?.len() < 2_000_000,
        "Недопустимый размер Wintun"
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    ensure!(
        hex::encode(hash.finalize()) == PIN,
        "Не совпадает контрольная сумма Wintun 0.14.1 (SHA-256)"
    );
    Ok(file)
}

pub fn valid(ip: [u8; 4]) -> bool {
    ip[0] == 10 && (64..=239).contains(&ip[1]) && (1..=254).contains(&ip[3])
}
pub fn choose() -> Result<[u8; 4]> {
    for _ in 0..96 {
        let ip = [10, 64 + rand::random::<u8>() % 176, rand::random(), 1];
        match unsafe { zv_subnet_free(ip.as_ptr()) } {
            0 => return Ok(ip),
            1227 => continue,
            e => checked(e)?,
        }
    }
    anyhow::bail!("Не найдена свободная подсеть для ZVONOK")
}

/// Only unfragmented IPv4 echo and a dedicated, symmetric application UDP port.
/// Reject routing options, broadcast, transit, and all system service ports.
pub fn allowed(packet: &[u8], local: [u8; 4], incoming: bool) -> bool {
    if !(28..=1500).contains(&packet.len())
        || packet[0] != 0x45
        || packet[6] & 0xbf != 0
        || packet[7] != 0
        || packet[8] == 0
    {
        return false;
    }
    let word = |i: usize| u16::from_be_bytes([packet[i], packet[i + 1]]) as usize;
    if word(2) != packet.len() {
        return false;
    }
    let src: [u8; 4] = packet[12..16].try_into().unwrap();
    let dst: [u8; 4] = packet[16..20].try_into().unwrap();
    if src == dst
        || src[..3] != dst[..3]
        || !valid(src)
        || !valid(dst)
        || local != if incoming { dst } else { src }
    {
        return false;
    }
    match packet[9] {
        1 => matches!(packet[20], 0 | 8) && packet[21] == 0,
        17 => word(20) == 55077 && word(22) == 55077 && word(24) == packet.len() - 20,
        _ => false,
    }
}

// SAFETY: adapter.cpp passes a live Wintun/read buffer and a four-byte address.
#[no_mangle]
unsafe extern "C" fn zv_allowed(
    data: *const u8,
    len: usize,
    ip: *const u8,
    incoming: bool,
) -> bool {
    allowed(
        std::slice::from_raw_parts(data, len),
        *ip.cast::<[u8; 4]>(),
        incoming,
    )
}
fn pipe_name(nonce: Uuid) -> String {
    format!(r"\\.\pipe\zvonok-{nonce}")
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn worker(test: bool) -> Result<()> {
    let _locked = verify()?;
    let path: Vec<_> = dll()?.as_os_str().encode_wide().chain([0]).collect();
    let mut args = std::env::args().skip(2);
    let ip = if test {
        choose()?
    } else {
        args.next().context("IP")?.parse::<Ipv4Addr>()?.octets()
    };
    ensure!(valid(ip), "Адрес вне диапазона");
    let channel = if test {
        None
    } else {
        Some(wide(&pipe_name(args.next().context("Канал")?.parse()?)))
    };
    checked(unsafe {
        zv_adapter(
            path.as_ptr(),
            ip.as_ptr(),
            channel.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
        )
    })
}

pub async fn open(ip: [u8; 4]) -> Result<(NamedPipeServer, u32)> {
    ensure!(valid(ip), "Адрес вне диапазона");
    checked(unsafe { zv_subnet_free(ip.as_ptr()) })?;
    let nonce = Uuid::new_v4();
    let mut pipe = ServerOptions::new()
        .reject_remote_clients(true)
        .first_pipe_instance(true)
        .max_instances(1)
        .create(pipe_name(nonce))?;
    let pid = tokio::task::spawn_blocking(move || -> Result<_> {
        let _locked = verify()?;
        let args = wide(&format!("--adapter {} {nonce}", Ipv4Addr::from(ip)));
        let mut pid = 0;
        checked(unsafe { zv_launch(args.as_ptr(), &mut pid) })?;
        Ok(pid)
    })
    .await??;
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        pipe.connect().await?;
        ensure!(
            unsafe { zv_verify_client(pipe.as_raw_handle(), pid) },
            "Не подтверждён процесс адаптера"
        );
        checked(pipe.read_u32_le().await?)?;
        let version = pipe.read_u32_le().await?;
        Ok((pipe, version))
    })
    .await
    .context("Нет ответа адаптера")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_virtual_ip_traffic() {
        let local = [10, 77, 5, 1];
        let mut packet = [0u8; 28];
        packet[0] = 0x45;
        packet[3] = 28;
        packet[8] = 64;
        packet[9] = 1;
        packet[20] = 8;
        packet[12..16].copy_from_slice(&[10, 77, 5, 2]);
        packet[16..20].copy_from_slice(&local);
        assert!(allowed(&packet, local, true));
        assert!(!allowed(&packet, local, false));
        for (index, value) in [
            (0, 0x46),
            (3, 27),
            (6, 32),
            (7, 1),
            (9, 6),
            (9, 17),
            (12, 192),
            (15, 255),
            (19, 3),
            (20, 5),
        ] {
            let mut bad = packet;
            bad[index] = value;
            assert!(!allowed(&bad, local, true));
        }
        packet[9] = 17;
        packet[20..24].copy_from_slice(&[0xd7, 0x25, 0xd7, 0x25]);
        packet[25] = 8;
        assert!(allowed(&packet, local, true));
        packet[22..24].copy_from_slice(&445u16.to_be_bytes());
        assert!(!allowed(&packet, local, true));
    }
}

//! High-Speed USB-OTG CDC-ACM console for ESP-Mosaico's single USB-C port (`USB_HS`).

use core::cell::UnsafeCell;
use core::fmt::{Arguments, Write};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::task::Waker;
use embassy_futures::join::join3;
use embassy_futures::yield_now;
use embassy_usb::class::cdc_acm::device::{CdcAcmClass, Config as CdcConfig, State};
use embassy_usb::{Builder, Config};
use esp_hal::peripherals::USB_HS;
use esp_hal::usb::otg::Usb;
use esp_hal::usb::otg::embassy_usb_device::{Config as OtgConfig, Driver};

#[unsafe(no_mangle)]
fn _embassy_time_now() -> u64 {
    esp_hal::time::Instant::now()
        .duration_since_epoch()
        .as_micros()
}

#[unsafe(no_mangle)]
fn _embassy_time_schedule_wake(_at: u64, waker: &Waker) {
    waker.wake_by_ref();
}

const LOG_CAP: usize = 8192;

struct RingLog {
    buf: [u8; LOG_CAP],
    head: usize,
}

struct SharedLog {
    locked: AtomicBool,
    published: AtomicUsize,
    inner: UnsafeCell<RingLog>,
}
unsafe impl Sync for SharedLog {}

static LOG: SharedLog = SharedLog {
    locked: AtomicBool::new(false),
    published: AtomicUsize::new(0),
    inner: UnsafeCell::new(RingLog {
        buf: [0; LOG_CAP],
        head: 0,
    }),
};
static SERVING: AtomicBool = AtomicBool::new(false);

impl Write for RingLog {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() {
            let slot = self.head % LOG_CAP;
            self.buf[slot] = b;
            self.head = self.head.wrapping_add(1);
        }
        Ok(())
    }
}

pub fn print(args: Arguments<'_>) {
    while LOG
        .locked
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    unsafe {
        let log = &mut *LOG.inner.get();
        let _ = log.write_fmt(args);
        LOG.published.store(log.head, Ordering::Release);
    }
    LOG.locked.store(false, Ordering::Release);
}

fn read_chunk(cursor: &mut usize, dst: &mut [u8]) -> usize {
    let head = LOG.published.load(Ordering::Acquire);
    if head == *cursor {
        return 0;
    }
    if head.wrapping_sub(*cursor) > LOG_CAP {
        *cursor = head.wrapping_sub(LOG_CAP);
    }
    let avail = head.wrapping_sub(*cursor);
    let n = avail.min(dst.len());
    while LOG
        .locked
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    unsafe {
        let log = &*LOG.inner.get();
        for (i, slot) in dst.iter_mut().take(n).enumerate() {
            *slot = log.buf[(*cursor + i) % LOG_CAP];
        }
    }
    LOG.locked.store(false, Ordering::Release);
    *cursor = cursor.wrapping_add(n);
    n
}

struct UsbLogger;

impl log::Log for UsbLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        print(format_args!("[{}] {}\r\n", record.level(), record.args()));
    }
    fn flush(&self) {}
}

static LOGGER: UsbLogger = UsbLogger;

pub fn init_logger() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Info);
}

pub fn serve(usb_hs: USB_HS<'static>) -> ! {
    SERVING.store(true, Ordering::Release);
    let mut ep_out_buf = [0u8; 2048];
    let mut config_desc = [0u8; 256];
    let mut bos_desc = [0u8; 256];
    let mut msos_desc = [0u8; 256];
    let mut control_buf = [0u8; 128];
    let mut state = State::new();

    let otg = Usb::new_hs(usb_hs);
    let mut otg_cfg = OtgConfig::default();
    otg_cfg.vbus_detection = false;
    let driver = Driver::new(otg, &mut ep_out_buf, otg_cfg);

    let mut config = Config::new(0x303a, 0x4002);
    config.manufacturer = Some("Espressif");
    config.product = Some("vecanim ESP-Mosaico CDC");
    config.serial_number = Some("vecanim-mosaico-001");
    config.max_power = 250;
    config.max_packet_size_0 = 64;

    let mut builder = Builder::new(
        driver,
        config,
        &mut config_desc,
        &mut bos_desc,
        &mut msos_desc,
        &mut control_buf,
    );
    let class = CdcAcmClass::new(&mut builder, &mut state, CdcConfig::new());
    let mut usb = builder.build();
    let (mut sender, _receiver, control) = class.split_with_control();

    let cdc_fut = async {
        let mut tx_buf = [0u8; 512];
        loop {
            sender.wait_connection().await;
            while !control.dtr() {
                control.control_changed().await;
            }
            let max_pkt = usize::from(sender.max_packet_size()).min(tx_buf.len());
            let mut cursor = 0usize;
            while control.dtr() {
                let n = read_chunk(&mut cursor, &mut tx_buf[..max_pkt]);
                if n > 0 {
                    if sender.write_packet(&tx_buf[..n]).await.is_err() {
                        break;
                    }
                    if n == max_pkt {
                        let _ = sender.write_packet(&[]).await;
                    }
                } else {
                    yield_now().await;
                }
            }
        }
    };

    let worker_fut = async {
        loop {
            let _ = crate::worker::core0_help_one_band();
            yield_now().await;
        }
    };

    embassy_futures::block_on(join3(usb.run(), cdc_fut, worker_fut));
    loop {
        core::hint::spin_loop();
    }
}

pub fn serve_from_panic() -> ! {
    if !SERVING.swap(true, Ordering::AcqRel) {
        let usb_hs = unsafe { USB_HS::steal() };
        serve(usb_hs);
    }
    loop {
        core::hint::spin_loop();
    }
}

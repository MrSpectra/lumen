// Lumen daemon v0.7 - трей-приложение + ambient на Windows.Graphics.Capture (WGC).
// Без аргументов = трей-иконка (ambient автостартует). CLI solid/cal остаются для отладки.
// WGC переживает полноэкранные игры (в отличие от Desktop Duplication/scrap, который дох).
// Протокол RE 2026-05-28: MI_00 vendor HID, 0x86 setSectionLED(range), 0x87 brightness, 0x8a speed, report-id 0, checksum sum%256.
#![windows_subsystem = "windows"]

use hidapi::{HidApi, HidDevice};
use rustfft::{num_complex::Complex, FftPlanner};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
};

const VID: u16 = 0x1A86;
const PID: u16 = 0xFE07;
const NLED: usize = 63;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "Lumen";

fn checksum(p: &[u8]) -> u8 {
    (p.iter().map(|&x| x as u32).sum::<u32>() % 256) as u8
}
fn section_range(msgid: u8, start: u8, end: u8, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut p: Vec<u8> = vec![0x52, 0x42, 0x10, msgid, 0x86, start, r, g, b, end, 0x40, r, g, b, 0xfe];
    p.push(checksum(&p));
    let mut out = vec![0u8];
    out.extend(p);
    out
}
fn set_brightness(msgid: u8, val: u8) -> Vec<u8> {
    let mut p: Vec<u8> = vec![0x52, 0x42, 0x07, msgid, 0x87, val];
    p.push(checksum(&p));
    let mut out = vec![0u8];
    out.extend(p);
    out
}
fn cmd7(msgid: u8, action: u8, val: u8) -> Vec<u8> {
    let mut p: Vec<u8> = vec![0x52, 0x42, 0x07, msgid, action, val];
    p.push(checksum(&p));
    let mut out = vec![0u8];
    out.extend(p);
    out
}
// SC screen-sync кадр (снят с DX Light 2026-05-28, capture-sync.log):
// 53 43 00 b1 <msgid> 80 01 | [R G B start end]*N секций | checksum(sum%256).
// Весь кадр режется на чанки по 64 байта, report-id 0x00 на каждый чанк.
// Ключевой выигрыш: вся лента за 1-3 HID-записи ВНЕ ЗАВИСИМОСТИ от числа зон
// (10 зон = 58 байт = одна запись), вместо одной 0x86-записи на каждую зону.
fn sync_frame(msgid: u8, entries: &[(u8, u8, u8, u8, u8)]) -> Vec<Vec<u8>> {
    let mut body: Vec<u8> = vec![0x53, 0x43, 0x00, 0xb1, msgid, 0x80, 0x01];
    for &(r, g, b, s, e) in entries {
        body.extend_from_slice(&[r, g, b, s, e]);
    }
    body.push(checksum(&body));
    body.chunks(64)
        .map(|c| {
            let mut out = Vec::with_capacity(c.len() + 1);
            out.push(0u8); // report-id на каждый чанк
            out.extend_from_slice(c);
            out
        })
        .collect()
}
// Отправить один SC-кадр (инкремент msgid с откатом на 8, как в захвате).
fn sc_send(dev: &HidDevice, msgid: &mut u8, entries: &[(u8, u8, u8, u8, u8)]) {
    *msgid = msgid.wrapping_add(1);
    if *msgid == 0 {
        *msgid = 8;
    }
    for chunk in sync_frame(*msgid, entries) {
        let _ = dev.write(&chunk);
    }
}
fn open_lamp() -> Option<HidDevice> {
    let api = HidApi::new().ok()?;
    let info = api
        .device_list()
        .find(|d| d.vendor_id() == VID && d.product_id() == PID && d.usage_page() >= 0xFF00)?;
    api.open_path(info.path()).ok()
}
fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = max;
    let s = if max <= 0.0 { 0.0 } else { d / max };
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    ((h + 360.0) % 360.0, s, v)
}
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

// Глобальный live-минимум яркости (доля 0..1, f32 в битах). apply() пишет из config, on_frame_arrived читает.
static FLOOR_BITS: AtomicU32 = AtomicU32::new(0);

// Глобальный live power-budget (доля 0..1, f32 в битах). 0 = не задано => без лимита. apply() пишет из config.
// Защита от перегрева/просадки БП: телеметрии тока у лампы нет, поэтому бюджет задаём долей от максимума.
static POWER_BITS: AtomicU32 = AtomicU32::new(0);

// Software power-limit: ток LED ∝ (R+G+B), лампа ещё аппаратно множит на brightness.
// budget = доля от максимума (все 63 LED белые на полной яркости). Если оценка тока выше -
// плавно скейлим ВСЮ ленту вниз, сохраняя цвета (оттенки те же, суммарный ток в безопасной зоне).
fn apply_power_limit(colors: &mut [(u8, u8, u8)], led_counts: &[usize], bright: u8) {
    let budget = f32::from_bits(POWER_BITS.load(Ordering::Relaxed));
    if budget <= 0.0 || budget >= 1.0 {
        return; // 0 = ещё не применён config (без лимита); >=1 = лимит выключен
    }
    let total_leds: usize = led_counts.iter().sum();
    if total_leds == 0 {
        return;
    }
    let max_current = total_leds as f32 * 3.0 * 255.0; // все LED белые
    let mut cur = 0.0f32;
    for (i, &(r, g, b)) in colors.iter().enumerate() {
        cur += (r as f32 + g as f32 + b as f32) * led_counts.get(i).copied().unwrap_or(1) as f32;
    }
    cur *= bright as f32 / 255.0; // аппаратная яркость тоже снижает реальный ток
    let cap = max_current * budget;
    if cur > cap && cur > 0.0 {
        let scale = cap / cur;
        for px in colors.iter_mut() {
            px.0 = (px.0 as f32 * scale) as u8;
            px.1 = (px.1 as f32 * scale) as u8;
            px.2 = (px.2 as f32 * scale) as u8;
        }
    }
}

// Lock-free канал между аудио-потоком и WGC-хендлером (читается в latency-критичном on_frame_arrived).
struct AudioShared {
    energy: AtomicU32, // 0..1, общая громкость (сглаженная)
    beat: AtomicU32,   // 0..1, затухающая вспышка на бит
}
impl AudioShared {
    fn new() -> Self {
        Self {
            energy: AtomicU32::new(0),
            beat: AtomicU32::new(0),
        }
    }
    fn set(&self, e: f32, b: f32) {
        self.energy.store(e.to_bits(), Ordering::Relaxed);
        self.beat.store(b.to_bits(), Ordering::Relaxed);
    }
    fn get(&self) -> (f32, f32) {
        (
            f32::from_bits(self.energy.load(Ordering::Relaxed)),
            f32::from_bits(self.beat.load(Ordering::Relaxed)),
        )
    }
}

// Одна зона ленты: диапазон LED + прямоугольная область выборки на экране (доли 0..1).
#[derive(Clone)]
struct ZoneSpec {
    led_start: u8,
    led_end: u8,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

// Разложить 63 LED по 3 сторонам (право/верх/лево) и привязать каждую зону к краевой полосе экрана.
// Право=правый край (снизу вверх), Верх=верхняя кромка (право->лево), Лево=левый край (сверху вниз).
// Выборка идёт ИЗ краёв картинки (полоса толщиной depth%), а не из всей зоны - отсюда сочность.
fn build_zones(edge: &EdgeCfg) -> Vec<ZoneSpec> {
    let depth = (edge.depth as f32 / 100.0).clamp(0.05, 0.45);
    let nled = NLED;
    let r = edge.right.clamp(1, nled - 2);
    let t = edge.top.clamp(1, nled - 1 - r);
    let l = nled - r - t;
    let seg = |count: usize| (count / 6).clamp(2, 8); // число зон на сторону
    let mut z = Vec::new();

    // ПРАВО: LED 1..r, idx растёт снизу(y=1) вверх(y=0).
    let nr = seg(r);
    for i in 0..nr {
        let ai = if edge.rev_right { nr - 1 - i } else { i }; // область с противоположного конца при реверсе
        let (a, b) = (ai as f32 / nr as f32, (ai + 1) as f32 / nr as f32);
        let ls = (r * i / nr) as u8 + 1;
        let le = ((r * (i + 1) / nr).max(r * i / nr + 1)) as u8;
        z.push(ZoneSpec {
            led_start: ls,
            led_end: le,
            x0: 1.0 - depth,
            x1: 1.0,
            y0: 1.0 - b,
            y1: 1.0 - a,
        });
    }
    // ВЕРХ: LED r+1..r+t, idx растёт право(x=1) -> лево(x=0).
    let nt = seg(t);
    for i in 0..nt {
        let ai = if edge.rev_top { nt - 1 - i } else { i };
        let (a, b) = (ai as f32 / nt as f32, (ai + 1) as f32 / nt as f32);
        let ls = (r + t * i / nt) as u8 + 1;
        let le = (r + (t * (i + 1) / nt).max(t * i / nt + 1)) as u8;
        z.push(ZoneSpec {
            led_start: ls,
            led_end: le,
            x0: 1.0 - b,
            x1: 1.0 - a,
            y0: 0.0,
            y1: depth,
        });
    }
    // ЛЕВО: LED r+t+1..63, idx растёт верх(y=0) -> низ(y=1).
    let nl = seg(l);
    for i in 0..nl {
        let ai = if edge.rev_left { nl - 1 - i } else { i };
        let (a, b) = (ai as f32 / nl as f32, (ai + 1) as f32 / nl as f32);
        let ls = (r + t + l * i / nl) as u8 + 1;
        let le = (r + t + (l * (i + 1) / nl).max(l * i / nl + 1)) as u8;
        z.push(ZoneSpec {
            led_start: ls,
            led_end: le,
            x0: 0.0,
            x1: depth,
            y0: a,
            y1: b,
        });
    }
    z
}

// Флаги, передаваемые в WGC-хендлер при старте захвата.
#[derive(Clone)]
struct Cfg {
    zones: Vec<ZoneSpec>,
    speed: u8,
    bright: u8,
    audio: Option<Arc<AudioShared>>,
}

// Обработчик кадров ambient: сглаживание зон + энергия сцены между кадрами.
// Источник кадров - Windows.Graphics.Capture (WGC); переживает полноэкранные игры (видит exclusive fullscreen).
struct AmbProc {
    tx: std::sync::mpsc::Sender<Vec<(u8, u8, u8)>>,
    zones: Vec<ZoneSpec>,
    sm: Vec<(f32, f32, f32)>,
    fc: u64,
    audio: Option<Arc<AudioShared>>,
    scene_energy: f32, // 0..1: динамика сцены (экшн<->покой), ведёт сглаживание/насыщенность/панч
}

// Поток записи в лампу: коалесинг до свежайшего кадра + 0x86 (проверенный транспорт).
// Пинг режется MERGE'ем: соседние зоны схожего цвета сливаются в ОДИН range-write.
// Тёмная/однотонная сцена -> 1-3 записи вместо 10. Пёстрый экшн -> до nz (не хуже базы).
fn writer_thread(
    rx: std::sync::mpsc::Receiver<Vec<(u8, u8, u8)>>,
    ranges: Vec<(u8, u8)>,
    speed: u8,
    bright: u8,
) {
    let dev = match open_lamp() {
        Some(d) => d,
        None => {
            dlog("writer: лампа не найдена");
            return;
        }
    };
    let _ = dev.write(&set_brightness(200, bright));
    std::thread::sleep(Duration::from_millis(20));
    let _ = dev.write(&cmd7(201, 0x8a, speed));
    let nz = ranges.len();
    let led_counts: Vec<usize> = ranges
        .iter()
        .map(|&(s, e)| (e as usize).saturating_sub(s as usize) + 1)
        .collect();
    let mut sent = vec![(0u8, 0u8, 0u8); nz];
    let mut msgid = 1u8;
    while let Ok(mut t) = rx.recv() {
        while let Ok(v) = rx.try_recv() {
            t = v; // только свежайший кадр (коалесинг)
        }
        if t.len() != nz {
            continue;
        }
        apply_power_limit(&mut t, &led_counts, bright); // защита от перегрева до отправки
        let mut z = 0usize;
        while z < nz {
            let (r, g, b) = t[z];
            // склеить соседние зоны с близким целевым цветом в одну группу
            let mut z2 = z;
            while z2 + 1 < nz {
                let n = t[z2 + 1];
                let cd = (n.0 as i16 - r as i16).abs()
                    + (n.1 as i16 - g as i16).abs()
                    + (n.2 as i16 - b as i16).abs();
                if cd > 24 {
                    break;
                }
                z2 += 1;
            }
            // писать только если в группе есть реальное изменение против показанного
            let changed = (z..=z2).any(|i| {
                (t[i].0 as i16 - sent[i].0 as i16).abs()
                    + (t[i].1 as i16 - sent[i].1 as i16).abs()
                    + (t[i].2 as i16 - sent[i].2 as i16).abs()
                    > 8
            });
            if changed {
                let start = ranges[z].0;
                let end = ranges[z2].1;
                msgid = msgid.wrapping_add(1);
                if msgid == 0 {
                    msgid = 1;
                }
                let _ = dev.write(&section_range(msgid, start, end, r, g, b));
                for i in z..=z2 {
                    sent[i] = (r, g, b);
                }
            }
            z = z2 + 1;
        }
    }
}

impl AmbProc {
    fn new(
        zones: Vec<ZoneSpec>,
        audio: Option<Arc<AudioShared>>,
        tx: std::sync::mpsc::Sender<Vec<(u8, u8, u8)>>,
    ) -> Self {
        let n = zones.len();
        Self {
            tx,
            zones,
            sm: vec![(0.0, 0.0, 0.0); n],
            fc: 0,
            audio,
            scene_energy: 0.0,
        }
    }

    // Обработать один захваченный кадр (BGRA, строки с padding = pitch). Логика идентична прежней WGC.
    fn process_frame(&mut self, data: &[u8], w: usize, h: usize, pitch: usize) {
        if w == 0 || h == 0 {
            return;
        }
        let step = 6usize;
        let nz = self.zones.len();
        let mut out = vec![(0u8, 0u8, 0u8); nz];
        // Адаптация ведётся энергией ПРОШЛОГО кадра (лаг 1 кадр при ~150fps незаметен).
        // Покой (e->0): мягкий дрейф, приглушённые цвета. Экшн (e->1): мгновенно, сочно, ярко.
        let scene_e = self.scene_energy;
        let floor = 0.55 + 0.35 * scene_e; // пол сглаживания: 0.55 спокойно .. 0.90 хлёстко
        let sat_boost = 1.3 + 0.6 * scene_e; // насыщенность: 1.3 пастель .. 1.9 кислота
        let val_boost = 1.45; // ровный яркий: яркость НЕ зависит от движения (scene_e красит только цвет: sat_boost/floor)
        let bright_floor = f32::from_bits(FLOOR_BITS.load(Ordering::Relaxed)); // live минимум яркости: поднимает дно тёмных зон
        let mut motion_sum = 0.0f32;
        for zi in 0..nz {
            let z = &self.zones[zi];
            let px0 = (z.x0 * w as f32) as usize;
            let px1 = ((z.x1 * w as f32) as usize).min(w).max(px0 + 1);
            let py0 = (z.y0 * h as f32) as usize;
            let py1 = ((z.y1 * h as f32) as usize).min(h).max(py0 + 1);
            let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
            let mut y = py0;
            while y < py1 {
                let row = y * pitch;
                let mut x = px0;
                while x < px1 {
                    let i = row + x * 4;
                    if i + 2 < data.len() {
                        sr += data[i + 2] as u64; // R
                        sg += data[i + 1] as u64; // G
                        sb += data[i] as u64; // B
                        n += 1;
                    }
                    x += step;
                }
                y += step;
            }
            if n == 0 {
                let s = self.sm[zi];
                out[zi] = (s.0 as u8, s.1 as u8, s.2 as u8);
                continue;
            }
            let (ar, ag, ab) = ((sr / n) as f32, (sg / n) as f32, (sb / n) as f32);
            let motion = {
                let s = self.sm[zi];
                (ar - s.0).abs() + (ag - s.1).abs() + (ab - s.2).abs()
            };
            motion_sum += motion;
            let a = if motion > 8.0 { 1.0 } else { floor };
            {
                let s = &mut self.sm[zi];
                s.0 = s.0 * (1.0 - a) + ar * a;
                s.1 = s.1 * (1.0 - a) + ag * a;
                s.2 = s.2 * (1.0 - a) + ab * a;
            }
            let s = self.sm[zi];
            let (hh, ss, vv) = rgb_to_hsv(s.0, s.1, s.2);
            out[zi] = hsv_to_rgb(hh, (ss * sat_boost).min(1.0), (vv * val_boost).max(bright_floor).min(1.0));
        }
        // Обновить энергию сцены: средн. движение по зонам -> [0..1], быстрый подъём / медленный спад.
        let frame_m = (motion_sum / nz.max(1) as f32 / 40.0).clamp(0.0, 1.0);
        self.scene_energy = if frame_m > self.scene_energy {
            self.scene_energy * 0.6 + frame_m * 0.4
        } else {
            self.scene_energy * 0.94 + frame_m * 0.06
        };
        // Fusion: яркая база экрана всегда + плавная модуляция громкостью + лёгкий акцент на бит.
        // BASE высокий -> экран парсится ярко даже в тишине (не тускло).
        // GAIN (громкость) даёт основной размах: громко реально ярче, тихо чуть тише.
        // BEAT мягкий -> бит/клики чувствуются, но не дёргают резкой вспышкой из темноты.
        if let Some(sh) = &self.audio {
            let (e, beat) = sh.get();
            const BASE: f32 = 1.0; // тишина = полная яркость экрана (не гасим); музыка добавляет панч поверх
            const GAIN: f32 = 0.40; // вклад громкости (плавный, главный размах)
            const BEAT: f32 = 0.14; // вклад бита (лёгкий акцент, не вспышка)
            let mult = BASE + GAIN * e + BEAT * beat;
            // Модуляция СОХРАНЯЕТ оттенок: множитель режется так, чтобы самый яркий канал не клипнулся.
            // Раньше каждый канал обрезался по 255 независимо -> на громком бите hue уплывал к белому/синему
            // (красная сцена синела). Теперь звук = чистый пульс яркости, цвет экрана не перекрашивается.
            for px in out.iter_mut() {
                let maxc = px.0.max(px.1).max(px.2) as f32;
                let m = if maxc > 0.0 { mult.min(255.0 / maxc) } else { mult };
                px.0 = ((px.0 as f32) * m).round() as u8;
                px.1 = ((px.1 as f32) * m).round() as u8;
                px.2 = ((px.2 as f32) * m).round() as u8;
            }
        }
        let _ = self.tx.send(out);
        self.fc += 1;
    }
}

// WGC-хендлер: владеет AmbProc и на каждый кадр отдаёт ему буфер. WGC живёт на своём GPU-потоке,
// frame pool аппаратный - не конкурирует с игрой за Desktop Duplication (отсюда нет лагов в fullscreen).
struct Amb {
    proc: AmbProc,
}
impl GraphicsCaptureApiHandler for Amb {
    type Flags = Cfg;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let Cfg {
            zones,
            speed,
            bright,
            audio,
        } = ctx.flags;
        let ranges: Vec<(u8, u8)> = zones.iter().map(|z| (z.led_start, z.led_end)).collect();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<(u8, u8, u8)>>();
        std::thread::spawn(move || writer_thread(rx, ranges, speed, bright));
        Ok(Amb {
            proc: AmbProc::new(zones, audio, tx),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _ctl: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let w = frame.width() as usize;
        let h = frame.height() as usize;
        if w == 0 || h == 0 {
            return Ok(());
        }
        let mut fb = frame.buffer()?;
        let pitch = fb.row_pitch() as usize;
        let data = fb.as_raw_buffer(); // BGRA, строки с padding (row_pitch)
        self.proc.process_frame(data, w, h, pitch);
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
type AmbControl =
    windows_capture::capture::CaptureControl<Amb, <Amb as GraphicsCaptureApiHandler>::Error>;

// ---- Прямые команды лампе (вне ambient) ----
fn lamp_solid(r: u8, g: u8, b: u8, bright: u8) {
    if let Some(dev) = open_lamp() {
        let _ = dev.write(&set_brightness(200, bright));
        std::thread::sleep(Duration::from_millis(20));
        for k in 0..3u8 {
            let _ = dev.write(&section_range(k + 1, 1, NLED as u8, r, g, b));
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

fn start_ambient(
    mon_idx: usize,
    edge: &EdgeCfg,
    speed: u8,
    bright: u8,
    audio: Option<Arc<AudioShared>>,
    fps: u32,
) -> Option<AmbControl> {
    let monitors = Monitor::enumerate().ok()?;
    let monitor = monitors
        .into_iter()
        .nth(mon_idx)
        .or_else(|| Monitor::primary().ok())?;
    // FPS cap: раньше WGC стоял на 3мс (~333 fps) и душил GPU/CPU в играх. Берём из конфига (по умолч. 30 fps).
    let interval = (1000 / fps.clamp(15, 144)) as u64;
    let settings = Settings::new(
        monitor,
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(Duration::from_millis(interval)),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        Cfg {
            zones: build_zones(edge),
            speed,
            bright,
            audio,
        },
    );
    Amb::start_free_threaded(settings).ok()
}

// Аудио-поток для Fusion: loopback + FFT -> сглаженная энергия + beat в AudioShared (лампу не трогает).
fn audio_thread(running: Arc<AtomicBool>, shared: Arc<AudioShared>) {
    use wasapi::{
        get_default_device, initialize_mta, Direction, SampleType, StreamMode, WaveFormat,
    };
    let _ = initialize_mta();
    dlog("audio: start");
    let setup = (|| -> Result<_, Box<dyn std::error::Error>> {
        let device = get_default_device(&Direction::Render)?;
        let mut audio_client = device.get_iaudioclient()?;
        let fmt = WaveFormat::new(32, 32, &SampleType::Float, 48000, 2, None);
        let (_def, min_time) = audio_client.get_device_period()?;
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: min_time,
        };
        audio_client.initialize_client(&fmt, &Direction::Capture, &mode)?;
        let h_event = audio_client.set_get_eventhandle()?;
        let capture_client = audio_client.get_audiocaptureclient()?;
        audio_client.start_stream()?;
        Ok((audio_client, h_event, capture_client))
    })();
    let (_audio_client, h_event, capture_client) = match setup {
        Ok(v) => {
            dlog("audio: loopback OK");
            v
        }
        Err(e) => {
            dlog(&format!("audio: loopback FAIL: {}", e));
            return;
        }
    };

    let hann: Vec<f32> = (0..FFT_SIZE)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32).cos())
        .collect();
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(FFT_SIZE * 16);
    let mut samples: Vec<f32> = Vec::with_capacity(FFT_SIZE * 4);
    let mut buf: Vec<Complex<f32>> = vec![Complex { re: 0.0, im: 0.0 }; FFT_SIZE]; // переиспользуем, не аллоцируем ~188 раз/с
    let bin_hz = 48000.0 / FFT_SIZE as f32;
    let kbass = ((150.0 / bin_hz) as usize).clamp(2, FFT_SIZE / 2);
    // beat-детектор: spectral flux баса + адаптивный порог + рефрактерный период.
    let (mut agc, mut energy_sm, mut beat) = (1.0f32, 0.0f32, 0.0f32);
    let (mut prev_bass, mut flux_avg, mut flux_var) = (0.0f32, 0.0f32, 0.0f32);
    let mut refractory = 0u32;
    const REFRACTORY: u32 = 18; // ~95мс при hop 256/48к: гасим двойные срабатывания на одном ударе

    while running.load(Ordering::Relaxed) {
        if capture_client.read_from_device_to_deque(&mut queue).is_err() {
            break;
        }
        while queue.len() >= 8 {
            let mut b = [0u8; 8];
            for x in b.iter_mut() {
                *x = queue.pop_front().unwrap();
            }
            let l = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let r = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            samples.push(0.5 * (l + r));
        }
        while samples.len() >= FFT_SIZE {
            for i in 0..FFT_SIZE {
                buf[i].re = samples[i] * hann[i];
                buf[i].im = 0.0;
            }
            fft.process(&mut buf);
            let total: f32 = buf[1..FFT_SIZE / 2].iter().map(|c| c.norm()).sum();
            let bass: f32 = buf[1..kbass].iter().map(|c| c.norm()).sum();

            // Spectral flux: положительный прирост энергии баса = атака удара.
            let flux = (bass - prev_bass).max(0.0);
            prev_bass = bass;
            // Адаптивный порог под трек: среднее + 1.6σ скользящего окна flux.
            flux_avg = flux_avg * 0.98 + flux * 0.02;
            let dev = flux - flux_avg;
            flux_var = flux_var * 0.98 + dev * dev * 0.02;
            let thresh = flux_avg + 1.6 * flux_var.sqrt();
            if refractory == 0 && flux > thresh && bass > agc * 0.03 {
                beat = 1.0;
                refractory = REFRACTORY;
            }
            if refractory > 0 {
                refractory -= 1;
            }
            beat *= 0.90; // спад вспышки (пересчитан под hop 256)

            // мягкий AGC: быстрый подъём к пику, медленный спад (без слепящих скачков)
            if total > agc {
                agc += (total - agc) * 0.04;
            } else {
                agc *= 0.9996;
            }
            agc = agc.max(1.0);
            let e = (total / agc).clamp(0.0, 1.0);
            energy_sm = if e > energy_sm {
                energy_sm * 0.63 + e * 0.37
            } else {
                energy_sm * 0.92 + e * 0.08
            };
            shared.set(energy_sm, beat.clamp(0.0, 1.0));
            samples.drain(0..HOP);
        }
        let _ = h_event.wait_for_event(200);
    }
    shared.set(0.0, 0.0);
}

// ---- Музыкальный движок v2: band power + бит-волна + палитры ----
const FFT_SIZE: usize = 2048; // 23Гц/бин - бас разрешается (было 1024 -> 46Гц, мазал низы)
const HOP: usize = 256; // 87.5% overlap, ~188 кадров/с -> вдвое меньше латентность реакции (было 512)

// Палитры музыкального режима. t in [0,1] -> hue. Насыщенность/яркость считает движок.
#[derive(Clone, Copy)]
enum Palette {
    Neon,    // cyan -> magenta (дефолт, сочный)
    Fire,    // red -> yellow (тёплый)
    Ocean,   // teal -> deep blue (холодный)
    Aurora,  // green -> violet (северное сияние)
    Rainbow, // полный спектр
}
impl Palette {
    fn from_idx(i: u8) -> Palette {
        match i {
            1 => Palette::Fire,
            2 => Palette::Ocean,
            3 => Palette::Aurora,
            4 => Palette::Rainbow,
            _ => Palette::Neon,
        }
    }
    fn hue(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Palette::Neon => 180.0 + t * 160.0,
            Palette::Fire => t * 55.0,
            Palette::Ocean => 175.0 + t * 90.0,
            Palette::Aurora => 110.0 + t * 180.0,
            Palette::Rainbow => t * 300.0,
        }
    }
}

// Живые коэффициенты музыки (ползунки UI). f32 в битах AtomicU32, читаются в потоке без локов.
struct MusicParams {
    beat: AtomicU32,
    gamma: AtomicU32,
    wave: AtomicU32,
    sens: AtomicU32,
}
impl MusicParams {
    fn from_cfg(m: &MusicCfg) -> Self {
        Self {
            beat: AtomicU32::new(m.beat.to_bits()),
            gamma: AtomicU32::new(m.gamma.to_bits()),
            wave: AtomicU32::new(m.wave.to_bits()),
            sens: AtomicU32::new(m.sens.to_bits()),
        }
    }
    fn set(&self, m: &MusicCfg) {
        self.beat.store(m.beat.to_bits(), Ordering::Relaxed);
        self.gamma.store(m.gamma.to_bits(), Ordering::Relaxed);
        self.wave.store(m.wave.to_bits(), Ordering::Relaxed);
        self.sens.store(m.sens.to_bits(), Ordering::Relaxed);
    }
    fn get(&self) -> (f32, f32, f32, f32) {
        (
            f32::from_bits(self.beat.load(Ordering::Relaxed)),
            f32::from_bits(self.gamma.load(Ordering::Relaxed)),
            f32::from_bits(self.wave.load(Ordering::Relaxed)),
            f32::from_bits(self.sens.load(Ordering::Relaxed)),
        )
    }
}

// Музыкальный движок: держит состояние между кадрами (плавность + бегущая волна).
// Каждая зона = лог-полоса частот (бас на краях ленты/углах, верха в центре/верху экрана).
// Цвет ведёт музыка (спектральный баланс), бит впрыскивает волну -> видимое движение по ленте.
struct MusicEngine {
    zones: usize,
    bands: Vec<f32>, // сглаженная энергия по зонам (peak-hold + decay)
    wave: Vec<f32>,  // бегущая волна (впрыск на бит, диффузия к центру)
    agc: f32,        // авто-громкость (адаптация под трек)
    prev_bass: f32,  // бас прошлого кадра для spectral flux
    flux_avg: f32,   // скользящее среднее flux (адаптивный порог)
    flux_var: f32,   // скользящая дисперсия flux
    refractory: u32, // блокировка повторного бита на одном ударе
    beat: f32,       // затухающая вспышка бита
    hue_drift: f32,  // медленный дрейф базового цвета по спектру
    palette: Palette,
    p_beat: f32,  // сила бит-вспышки (ползунок)
    p_gamma: f32, // гамма яркости (ползунок)
    p_wave: f32,  // сила волны (ползунок)
    p_sens: f32,  // чувствительность (ползунок)
}
impl MusicEngine {
    fn new(zones: usize, palette: Palette) -> Self {
        Self {
            zones,
            bands: vec![0.0; zones],
            wave: vec![0.0; zones],
            agc: 1.0,
            prev_bass: 0.0,
            flux_avg: 0.0,
            flux_var: 0.0,
            refractory: 0,
            beat: 0.0,
            hue_drift: 0.5,
            palette,
            p_beat: 0.7,
            p_gamma: 0.5,
            p_wave: 1.0,
            p_sens: 1.0,
        }
    }

    fn process(&mut self, mags: &[f32], sr: f32) -> Vec<(u8, u8, u8)> {
        let z = self.zones;
        if z == 0 || mags.len() < 4 {
            return vec![(0, 0, 0); z];
        }
        let fft_size = mags.len() * 2;
        let bin_hz = sr / fft_size as f32;
        let c = (z as f32 - 1.0) / 2.0;
        let (f_lo, f_hi) = (30.0f32, 16000.0f32);

        // 1) Band power: интеграл по лог-полосе на каждую зону (не 1 бин - отсюда плавность).
        let mut raw = vec![0.0f32; z];
        let mut frame_max = 1e-6f32;
        for zi in 0..z {
            let t = if c > 0.0 { (zi as f32 - c).abs() / c } else { 0.0 }; // 0 центр .. 1 край
            let bandpos = 1.0 - t; // 0 край(бас) .. 1 центр(верх)
            let hw = 0.5 / z as f32;
            let p0 = (bandpos - hw).clamp(0.0, 1.0);
            let p1 = (bandpos + hw).clamp(0.0, 1.0);
            let fa = f_lo * (f_hi / f_lo).powf(p0);
            let fb = f_lo * (f_hi / f_lo).powf(p1);
            let ka = ((fa / bin_hz) as usize).max(1);
            let kb = ((fb / bin_hz) as usize).max(ka + 1).min(mags.len() - 1);
            let s: f32 = mags[ka..=kb].iter().sum();
            let e = s / ((kb - ka + 1) as f32).sqrt(); // нормировка ширины полосы
            raw[zi] = e;
            if e > frame_max {
                frame_max = e;
            }
        }

        // 2) Медленный AGC под громкость трека (быстрый подъём к пику, медленный спад).
        self.agc = (self.agc * 0.985).max(frame_max).max(1.0);

        // 3) peak-hold + decay: быстрый attack, плавный спад -> нет дёрганья (под hop 256).
        for zi in 0..z {
            let norm = (raw[zi] / self.agc * self.p_sens).clamp(0.0, 1.0);
            if norm > self.bands[zi] {
                self.bands[zi] = self.bands[zi] * 0.59 + norm * 0.41;
            } else {
                self.bands[zi] *= 0.93;
            }
        }

        // 4) Beat detection: spectral flux баса + адаптивный порог + рефрактерный период.
        let kbass = ((150.0 / bin_hz) as usize).clamp(2, mags.len());
        let bass: f32 = mags[1..kbass].iter().sum();
        let flux = (bass - self.prev_bass).max(0.0);
        self.prev_bass = bass;
        self.flux_avg = self.flux_avg * 0.98 + flux * 0.02;
        let dev = flux - self.flux_avg;
        self.flux_var = self.flux_var * 0.98 + dev * dev * 0.02;
        let thresh = self.flux_avg + 1.6 * self.flux_var.sqrt();
        if self.refractory == 0 && flux > thresh && bass > self.agc * 0.03 {
            self.beat = 1.0;
            self.wave[0] = self.p_wave;
            self.wave[z - 1] = self.p_wave;
            self.refractory = 18; // ~95мс при hop 256
        }
        if self.refractory > 0 {
            self.refractory -= 1;
        }
        self.beat *= 0.92;

        // 5) Распространение волны (диффузия к центру + затухание) = движение по ленте.
        let prev = self.wave.clone();
        for zi in 0..z {
            let l = if zi > 0 { prev[zi - 1] } else { prev[zi] };
            let r = if zi < z - 1 { prev[zi + 1] } else { prev[zi] };
            self.wave[zi] = (prev[zi] * 0.55 + (l + r) * 0.225) * 0.95;
        }

        // 6) Спектральный баланс (края=бас vs центр=верх) -> дрейф цвета по палитре.
        let edge_e = (self.bands[0] + self.bands[z - 1]) * 0.5;
        let center_e = self.bands[z / 2];
        let balance = if edge_e + center_e > 1e-3 {
            center_e / (edge_e + center_e)
        } else {
            0.5
        };
        self.hue_drift = self.hue_drift * 0.97 + balance * 0.03;

        // 7) Рендер: цвет от палитры (баланс + лёгкий разброс по позиции), яркость от энергии+волны.
        let mut out = vec![(0u8, 0u8, 0u8); z];
        for zi in 0..z {
            let pos = zi as f32 / (z - 1).max(1) as f32;
            let tcol = (self.hue_drift * 0.7 + pos * 0.3).clamp(0.0, 1.0);
            let hue = self.palette.hue(tcol);
            let energy = self.bands[zi].max(self.wave[zi]);
            let v = (energy * (1.0 + self.beat * self.p_beat))
                .clamp(0.0, 1.0)
                .powf(self.p_gamma); // gamma -> панч
            let sat = (1.0 - self.beat * 0.35).clamp(0.0, 1.0); // бит -> вспышка к белому
            out[zi] = hsv_to_rgb(hue, sat, v);
        }
        out
    }
}

fn music_thread(
    running: Arc<AtomicBool>,
    zones: usize,
    speed: u8,
    bright: u8,
    palette: Arc<AtomicU32>,
    params: Arc<MusicParams>,
) {
    use wasapi::{
        get_default_device, initialize_mta, Direction, SampleType, StreamMode, WaveFormat,
    };
    let _ = initialize_mta();
    dlog("music: start");

    // loopback = render-устройство, инициализированное как Capture (крейт сам ставит флаг LOOPBACK)
    let setup = (|| -> Result<_, Box<dyn std::error::Error>> {
        let device = get_default_device(&Direction::Render)?;
        let mut audio_client = device.get_iaudioclient()?;
        let fmt = WaveFormat::new(32, 32, &SampleType::Float, 48000, 2, None);
        let (_def, min_time) = audio_client.get_device_period()?;
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: min_time,
        };
        audio_client.initialize_client(&fmt, &Direction::Capture, &mode)?;
        let h_event = audio_client.set_get_eventhandle()?;
        let capture_client = audio_client.get_audiocaptureclient()?;
        audio_client.start_stream()?;
        Ok((audio_client, h_event, capture_client))
    })();
    let (_audio_client, h_event, capture_client) = match setup {
        Ok(v) => {
            dlog("music: loopback OK");
            v
        }
        Err(e) => {
            dlog(&format!("music: loopback FAIL: {}", e));
            return;
        }
    };

    let dev = match open_lamp() {
        Some(d) => d,
        None => {
            dlog("music: лампа не найдена");
            return;
        }
    };
    let _ = dev.write(&set_brightness(200, bright));
    std::thread::sleep(Duration::from_millis(20));
    let _ = dev.write(&cmd7(201, 0x8a, speed));

    let hann: Vec<f32> = (0..FFT_SIZE)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32).cos())
        .collect();
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);

    let mut queue: VecDeque<u8> = VecDeque::with_capacity(FFT_SIZE * 16);
    let mut samples: Vec<f32> = Vec::with_capacity(FFT_SIZE * 4);
    let mut sent = vec![(0u8, 0u8, 0u8); zones];
    let led_counts: Vec<usize> = (0..zones)
        .map(|z| {
            let zr = zones - 1 - z;
            let start = zr * NLED / zones + 1;
            let end = ((zr + 1) * NLED / zones).max(zr * NLED / zones + 1);
            end - start + 1
        })
        .collect();
    let mut msgid = 1u8;
    let mut engine = MusicEngine::new(zones, Palette::from_idx(palette.load(Ordering::Relaxed) as u8));
    let mut wins = 0u64;
    let mut buf: Vec<Complex<f32>> = vec![Complex { re: 0.0, im: 0.0 }; FFT_SIZE]; // переиспользуем, не аллоцируем ~188 раз/с
    let mut mags: Vec<f32> = vec![0.0; FFT_SIZE / 2];

    while running.load(Ordering::Relaxed) {
        if capture_client.read_from_device_to_deque(&mut queue).is_err() {
            dlog("music: read FAIL");
            break;
        }
        // байты -> моно f32 (32-bit float stereo, blockalign=8)
        while queue.len() >= 8 {
            let mut b = [0u8; 8];
            for x in b.iter_mut() {
                *x = queue.pop_front().unwrap();
            }
            let l = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let r = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            samples.push(0.5 * (l + r));
        }
        // окна с перекрытием
        while samples.len() >= FFT_SIZE {
            for i in 0..FFT_SIZE {
                buf[i].re = samples[i] * hann[i];
                buf[i].im = 0.0;
            }
            fft.process(&mut buf);
            for i in 0..FFT_SIZE / 2 {
                mags[i] = buf[i].norm();
            }
            engine.palette = Palette::from_idx(palette.load(Ordering::Relaxed) as u8);
            let (pb, pg, pw, ps) = params.get();
            engine.p_beat = pb;
            engine.p_gamma = pg;
            engine.p_wave = pw;
            engine.p_sens = ps;
            let mut colors = engine.process(&mags, 48000.0);
            apply_power_limit(&mut colors, &led_counts, bright); // защита от перегрева
            wins += 1;
            if wins % 50 == 0 {
                dlog(&format!(
                    "music: wins={} agc={:.1} beat={:.2}",
                    wins, engine.agc, engine.beat
                ));
            }
            for z in 0..zones {
                let (r, g, b) = colors[z];
                let last = sent[z];
                let diff = (r as i16 - last.0 as i16).abs()
                    + (g as i16 - last.1 as i16).abs()
                    + (b as i16 - last.2 as i16).abs();
                if diff <= 6 {
                    continue;
                }
                let zr = zones - 1 - z;
                let start = (zr * NLED / zones + 1) as u8;
                let end = (((zr + 1) * NLED / zones).max(zr * NLED / zones + 1)) as u8;
                msgid = msgid.wrapping_add(1);
                if msgid == 0 {
                    msgid = 1;
                }
                let _ = dev.write(&section_range(msgid, start, end, r, g, b));
                sent[z] = (r, g, b);
            }
            samples.drain(0..HOP);
        }
        let _ = h_event.wait_for_event(200);
    }
}

// ---- Автозапуск через реестр ----
fn autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(RUN_NAME))
        .is_ok()
}
fn set_autostart(enable: bool) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if enable {
        if let Ok(exe) = std::env::current_exe() {
            if let Ok((run, _)) = hkcu.create_subkey(RUN_KEY) {
                let _ = run.set_value(RUN_NAME, &exe.to_string_lossy().to_string());
            }
        }
    } else if let Ok(run) = hkcu.open_subkey_with_flags(RUN_KEY, winreg::enums::KEY_ALL_ACCESS) {
        let _ = run.delete_value(RUN_NAME);
    }
}

fn dlog(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("lumen.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", msg);
    }
}

fn show_error(s: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let body: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "Lumen".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

fn make_icon() -> tray_icon::Icon {
    let size = 32u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let (cx, cy, rad) = (15.5f32, 15.5f32, 15.0f32);
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let d = (dx * dx + dy * dy).sqrt();
            let i = ((y * size + x) * 4) as usize;
            if d <= rad {
                let t = y as f32 / size as f32; // верх - пурпур, низ - голубой
                rgba[i] = (255.0 * (1.0 - t)) as u8;
                rgba[i + 1] = (40.0 + 150.0 * t) as u8;
                rgba[i + 2] = 220;
                rgba[i + 3] = 255;
            }
        }
    }
    tray_icon::Icon::from_rgba(rgba, size, size).expect("icon")
}

// ---- Config: общий контракт с Electron UI (%APPDATA%\lumen\config.json) ----
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct EdgeCfg {
    right: usize,
    top: usize,
    left: usize,
    depth: u32, // % толщины краевой полосы экрана для выборки (5..40)
    // Реверс направления стороны: если цвета на стороне идут «задом наперёд» (красный справа
    // экрана светится не там), включить флаг этой стороны. led-диапазон тот же, область экрана
    // берётся с противоположного конца стороны. default false = прежнее поведение.
    #[serde(default)]
    rev_right: bool,
    #[serde(default)]
    rev_top: bool,
    #[serde(default)]
    rev_left: bool,
}
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct MusicCfg {
    beat: f32,  // сила вспышки на бит (0..1.5)
    gamma: f32, // контраст яркости (0.3..1.0, меньше = ярче слабые)
    wave: f32,  // сила/скорость бегущей волны (0..1.5)
    sens: f32,  // чувствительность отклика (0.5..2.0)
}
fn default_floor() -> f32 {
    0.40
}
fn default_power_limit() -> f32 {
    0.75
}
fn default_capture_fps() -> u32 {
    30
}
fn default_lang() -> String {
    "en".into()
}
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Config {
    mode: String, // fusion|ambient|music|solid|off
    palette: u32,
    brightness: u8,
    zones: usize,
    speed: u8,
    monitor: usize,
    solid: [u8; 3],
    edge: EdgeCfg,
    music: MusicCfg,
    #[serde(default = "default_floor")]
    floor: f32, // минимум яркости 0..1: дно ambient/fusion, лампа не тускнеет в покое
    #[serde(default = "default_power_limit")]
    power_limit: f32, // бюджет тока 0..1: 1.0 = без лимита, 0.75 = не выше 75% полного белого (защита от перегрева)
    #[serde(default = "default_capture_fps")]
    capture_fps: u32, // кадров/с захвата экрана: меньше = меньше нагрузка в играх (15..144, по умолч. 30)
    #[serde(default = "default_lang")]
    lang: String, // UI language (en|cs|ru): used by the Electron UI/tray, ignored by the engine; kept here so daemon rewrites preserve it
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "fusion".into(),
            palette: 0,
            brightness: 0xFF,
            zones: 10,
            speed: 1,
            monitor: 0,
            solid: [255, 180, 110],
            edge: EdgeCfg {
                right: 17,
                top: 29,
                left: 17,
                depth: 15,
                rev_right: false,
                rev_top: false,
                rev_left: false,
            },
            music: MusicCfg {
                beat: 0.7,
                gamma: 0.5,
                wave: 1.0,
                sens: 1.0,
            },
            floor: 0.40,
            power_limit: 0.75,
            capture_fps: 30,
            lang: "en".into(),
        }
    }
}
fn config_path() -> std::path::PathBuf {
    let dir = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    std::path::Path::new(&dir).join("lumen").join("config.json")
}
fn load_config() -> Config {
    match std::fs::read_to_string(config_path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => Config::default(),
    }
}
fn save_config(c: &Config) {
    let p = config_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(c) {
        // atomic: temp + rename (REQ-092 защита от corruption)
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}
fn config_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(config_path()).ok()?.modified().ok()
}

struct App {
    capture: Option<AmbControl>,
    music: Option<Arc<AtomicBool>>,
    audio: Option<Arc<AtomicBool>>, // фоновый аудио-поток Fusion
    mon_idx: usize,
    zones: usize,
    speed: u8,
    bright: u8,
    music_palette: Arc<AtomicU32>, // 0..4, читается music_thread на лету
    cfg: Config,                   // декларативное желаемое состояние (источник истины)
    applied: Config,               // что реально применено к железу (для расчёта дельты)
    music_params: Arc<MusicParams>, // живые коэффициенты музыки (читаются в потоке)
}
impl App {
    fn from_config() -> Self {
        let cfg = load_config();
        let applied = Config {
            mode: "none".into(),
            ..cfg.clone()
        };
        let mut app = App {
            capture: None,
            music: None,
            audio: None,
            mon_idx: cfg.monitor,
            zones: cfg.zones,
            speed: cfg.speed,
            bright: cfg.brightness,
            music_palette: Arc::new(AtomicU32::new(cfg.palette)),
            music_params: Arc::new(MusicParams::from_cfg(&cfg.music)),
            applied,
            cfg,
        };
        app.apply();
        app
    }

    fn stop_all(&mut self) {
        if let Some(c) = self.capture.take() {
            let _ = c.stop();
        }
        if let Some(f) = self.music.take() {
            f.store(false, Ordering::Relaxed);
        }
        if let Some(f) = self.audio.take() {
            f.store(false, Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(80)); // дать освободить HID-хэндл
    }
    fn go_ambient(&mut self) {
        self.stop_all();
        let edge = self.cfg.edge.clone();
        let fps = self.cfg.capture_fps;
        self.capture = start_ambient(self.mon_idx, &edge, self.speed, self.bright, None, fps);
    }
    fn go_fusion(&mut self) {
        self.stop_all();
        let shared = Arc::new(AudioShared::new());
        let aflag = Arc::new(AtomicBool::new(true));
        let (f, sh) = (aflag.clone(), shared.clone());
        std::thread::spawn(move || audio_thread(f, sh));
        self.audio = Some(aflag);
        let edge = self.cfg.edge.clone();
        let fps = self.cfg.capture_fps;
        self.capture = start_ambient(self.mon_idx, &edge, self.speed, self.bright, Some(shared), fps);
    }
    fn go_music(&mut self) {
        self.stop_all();
        let flag = Arc::new(AtomicBool::new(true));
        let (f, z, s, b, pal, par) = (
            flag.clone(),
            self.zones,
            self.speed,
            self.bright,
            self.music_palette.clone(),
            self.music_params.clone(),
        );
        std::thread::spawn(move || music_thread(f, z, s, b, pal, par));
        self.music = Some(flag);
    }
    fn go_solid(&mut self, r: u8, g: u8, b: u8) {
        self.stop_all();
        lamp_solid(r, g, b, self.bright);
    }
    fn go_off(&mut self) {
        self.stop_all();
        lamp_solid(0, 0, 0, self.bright);
    }
    fn reapply(&mut self) {
        if self.audio.is_some() {
            self.go_fusion();
        } else if self.capture.is_some() {
            self.go_ambient();
        } else if self.music.is_some() {
            self.go_music();
        }
    }
    fn set_bright(&mut self, b: u8) {
        self.bright = b;
        if self.audio.is_some() || self.capture.is_some() || self.music.is_some() {
            self.reapply();
        } else if let Some(dev) = open_lamp() {
            let _ = dev.write(&set_brightness(202, b));
        }
    }
    // Применить желаемое self.cfg к железу, пересоздавая потоки только при реальной дельте.
    fn apply(&mut self) {
        let c = self.cfg.clone();
        self.music_palette.store(c.palette, Ordering::Relaxed);
        self.music_params.set(&c.music);
        FLOOR_BITS.store(c.floor.to_bits(), Ordering::Relaxed);
        POWER_BITS.store(c.power_limit.to_bits(), Ordering::Relaxed);
        let restart = c.mode != self.applied.mode
            || c.zones != self.applied.zones
            || c.monitor != self.applied.monitor
            || c.speed != self.applied.speed
            || c.capture_fps != self.applied.capture_fps
            || c.edge != self.applied.edge
            || (c.mode == "solid" && c.solid != self.applied.solid);
        self.mon_idx = c.monitor;
        self.zones = c.zones;
        self.speed = c.speed;
        if restart {
            self.bright = c.brightness;
            match c.mode.as_str() {
                "ambient" => self.go_ambient(),
                "music" => self.go_music(),
                "solid" => self.go_solid(c.solid[0], c.solid[1], c.solid[2]),
                "off" => self.go_off(),
                _ => self.go_fusion(),
            }
        } else if c.brightness != self.applied.brightness {
            self.set_bright(c.brightness);
        }
        self.applied = c;
    }

    // Изменения из трея: правят cfg как источник истины, применяют, сохраняют (persistence + sync с UI).
    fn set_mode(&mut self, m: &str) {
        self.cfg.mode = m.into();
        self.apply();
        save_config(&self.cfg);
    }
    fn ui_bright(&mut self, b: u8) {
        self.cfg.brightness = b;
        self.apply();
        save_config(&self.cfg);
    }
    fn ui_palette(&mut self, p: u32) {
        self.cfg.palette = p;
        self.apply();
        save_config(&self.cfg);
    }
    fn ui_monitor(&mut self, i: usize) {
        self.cfg.monitor = i;
        self.apply();
        save_config(&self.cfg);
    }
    fn ui_solid(&mut self, r: u8, g: u8, b: u8) {
        self.cfg.mode = "solid".into();
        self.cfg.solid = [r, g, b];
        self.apply();
        save_config(&self.cfg);
    }
}

fn run_tray() {
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::TrayIconBuilder;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, PostQuitMessage, SetTimer, TranslateMessage, MSG, WM_TIMER,
    };

    std::panic::set_hook(Box::new(|info| show_error(&format!("Паника: {}", info))));
    dlog("tray: start");

    let menu = Menu::new();
    let it_fusion = MenuItem::new("Fusion (экран + звук)", true, None);
    let it_ambient = MenuItem::new("Ambient (только экран)", true, None);
    let it_music = MenuItem::new("Музыка (только звук)", true, None);

    // цвета
    let colors: Vec<(MenuItem, (u8, u8, u8))> = vec![
        (MenuItem::new("Тёплый белый", true, None), (255, 180, 110)),
        (MenuItem::new("Холодный белый", true, None), (200, 220, 255)),
        (MenuItem::new("Красный", true, None), (255, 0, 0)),
        (MenuItem::new("Фиолетовый", true, None), (180, 0, 255)),
        (MenuItem::new("Голубой", true, None), (0, 200, 255)),
        (MenuItem::new("Зелёный", true, None), (0, 255, 80)),
    ];
    let sub_color = Submenu::new("Статичный цвет", true);
    for (it, _) in &colors {
        let _ = sub_color.append(it);
    }

    // яркость
    let brights: Vec<(MenuItem, u8)> = vec![
        (MenuItem::new("25%", true, None), 0x40),
        (MenuItem::new("50%", true, None), 0x80),
        (MenuItem::new("75%", true, None), 0xC0),
        (MenuItem::new("100%", true, None), 0xFF),
    ];
    let sub_bright = Submenu::new("Яркость", true);
    for (it, _) in &brights {
        let _ = sub_bright.append(it);
    }

    // мониторы
    let mon_count = Monitor::enumerate().map(|m| m.len()).unwrap_or(1).max(1);
    let monitors: Vec<(MenuItem, usize)> = (0..mon_count)
        .map(|i| (MenuItem::new(format!("Монитор #{}", i + 1), true, None), i))
        .collect();
    let sub_mon = Submenu::new("Монитор", true);
    for (it, _) in &monitors {
        let _ = sub_mon.append(it);
    }

    // палитра музыкального режима
    let palettes: Vec<(MenuItem, u32)> = vec![
        (MenuItem::new("Неон", true, None), 0),
        (MenuItem::new("Огонь", true, None), 1),
        (MenuItem::new("Океан", true, None), 2),
        (MenuItem::new("Аврора", true, None), 3),
        (MenuItem::new("Радуга", true, None), 4),
    ];
    let sub_pal = Submenu::new("Палитра музыки", true);
    for (it, _) in &palettes {
        let _ = sub_pal.append(it);
    }

    let it_off = MenuItem::new("Выключить лампу", true, None);
    let it_autostart = CheckMenuItem::new("Запуск с Windows", true, autostart_enabled(), None);
    let it_quit = MenuItem::new("Выход", true, None);

    let _ = menu.append(&it_fusion);
    let _ = menu.append(&it_ambient);
    let _ = menu.append(&it_music);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&sub_color);
    let _ = menu.append(&sub_bright);
    let _ = menu.append(&sub_mon);
    let _ = menu.append(&sub_pal);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&it_off);
    let _ = menu.append(&it_autostart);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&it_quit);

    let _tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Lumen")
        .with_icon(make_icon())
        .build()
        .expect("tray");

    let mut app = App::from_config(); // применяет сохранённый режим (дефолт fusion)
    let mut cfg_mtime = config_mtime();
    dlog(&format!("tray: built, capture={}", app.capture.is_some()));

    let menu_rx = MenuEvent::receiver();
    unsafe {
        SetTimer(None, 1, 250, None); // тик для слежки за config.json (правки из Electron UI)
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if msg.message == WM_TIMER {
                let now = config_mtime();
                if now != cfg_mtime {
                    cfg_mtime = now;
                    app.cfg = load_config();
                    app.apply();
                }
            }
            while let Ok(ev) = menu_rx.try_recv() {
                dlog(&format!("menu event id={:?}", ev.id));
                if ev.id == *it_quit.id() {
                    app.stop_all();
                    PostQuitMessage(0);
                } else if ev.id == *it_fusion.id() {
                    app.set_mode("fusion");
                } else if ev.id == *it_ambient.id() {
                    app.set_mode("ambient");
                } else if ev.id == *it_music.id() {
                    app.set_mode("music");
                } else if ev.id == *it_off.id() {
                    app.set_mode("off");
                } else if ev.id == *it_autostart.id() {
                    let now = autostart_enabled();
                    set_autostart(!now);
                    it_autostart.set_checked(!now);
                } else {
                    for (it, (r, g, b)) in &colors {
                        if ev.id == *it.id() {
                            app.ui_solid(*r, *g, *b);
                        }
                    }
                    for (it, v) in &brights {
                        if ev.id == *it.id() {
                            app.ui_bright(*v);
                        }
                    }
                    for (it, idx) in &monitors {
                        if ev.id == *it.id() {
                            app.ui_monitor(*idx);
                        }
                    }
                    for (it, idx) in &palettes {
                        if ev.id == *it.id() {
                            app.ui_palette(*idx);
                        }
                    }
                }
                // обновить mtime чтобы watch не перечитал свою же запись
                cfg_mtime = config_mtime();
            }
        }
    }
}

// Headless-движок: без трея и окна, управляется только config.json (лицо - Electron).
fn run_engine() {
    dlog("engine: start");
    let mut app = App::from_config();
    let mut mtime = config_mtime();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let now = config_mtime();
        if now != mtime {
            mtime = now;
            app.cfg = load_config();
            app.apply();
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // engine: headless-движок под управлением Electron (без трея)
    if args.len() >= 2 && args[1] == "engine" {
        run_engine();
        return;
    }

    // solid: `daemon solid ff0000`
    if args.len() >= 3 && args[1] == "solid" {
        let s = args[2].trim_start_matches('#');
        if s.len() == 6 {
            let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0);
            let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(0);
            let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(0);
            lamp_solid(r, g, b, 0xFF);
        }
        return;
    }

    // edges: калибровка геометрии 3-сторонней ленты. `daemon edges [R] [T]` (L = 63-R-T).
    // Право=КРАСНЫЙ, Верх=ЗЕЛЁНЫЙ, Лево=СИНИЙ. Глядим где реальные стыки сторон.
    if args.len() >= 2 && args[1] == "edges" {
        let r: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(17);
        let t: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(29);
        let r = r.clamp(1, NLED - 2);
        let t = t.clamp(1, NLED - 1 - r);
        if let Some(dev) = open_lamp() {
            let _ = dev.write(&set_brightness(200, 0xff));
            std::thread::sleep(Duration::from_millis(30));
            let _ = dev.write(&section_range(1, 1, r as u8, 255, 0, 0)); // право
            std::thread::sleep(Duration::from_millis(25));
            let _ = dev.write(&section_range(2, (r + 1) as u8, (r + t) as u8, 0, 255, 0)); // верх
            std::thread::sleep(Duration::from_millis(25));
            let _ = dev.write(&section_range(3, (r + t + 1) as u8, NLED as u8, 0, 0, 255)); // лево
        }
        return;
    }

    // music: чистый музыкальный режим для отладки. `daemon music [palette 0..4]`. Стоп - taskkill.
    if args.len() >= 2 && args[1] == "music" {
        let pal = args.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
        let running = Arc::new(AtomicBool::new(true));
        let params = Arc::new(MusicParams::from_cfg(&Config::default().music));
        music_thread(running, 10, 1, 0xFF, Arc::new(AtomicU32::new(pal)), params);
        return;
    }

    // cal: 7 цветных сегментов статично
    if args.len() >= 2 && args[1] == "cal" {
        if let Some(dev) = open_lamp() {
            let _ = dev.write(&set_brightness(200, 0xff));
            std::thread::sleep(Duration::from_millis(30));
            let segs: [(u8, u8, u8); 7] = [
                (255, 0, 0), (255, 128, 0), (255, 255, 0), (0, 255, 0),
                (0, 255, 255), (0, 0, 255), (255, 0, 255),
            ];
            for (k, &(r, g, b)) in segs.iter().enumerate() {
                let start = (k * NLED / 7 + 1) as u8;
                let end = ((k + 1) * NLED / 7).max(k * NLED / 7 + 1) as u8;
                let _ = dev.write(&section_range((k + 1) as u8, start, end, r, g, b));
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        return;
    }

    // bench: замер реальной латентности HID. Старый путь (N поштучных 0x86) vs новый (1 SC-кадр).
    // Числа в %TEMP%\lumen.log + MessageBox (консоли нет).
    if args.len() >= 2 && args[1] == "bench" {
        use std::time::Instant;
        let dev = match open_lamp() {
            Some(d) => d,
            None => {
                show_error("bench: лампа не найдена");
                return;
            }
        };
        let _ = dev.write(&cmd7(3, 0x93, 0x00));
        std::thread::sleep(Duration::from_millis(30));
        const ITERS: u32 = 100;
        let zones = 10usize;
        let ranges: Vec<(u8, u8)> = (0..zones)
            .map(|z| {
                let s = (z * NLED / zones + 1) as u8;
                let e = (((z + 1) * NLED / zones).max(z * NLED / zones + 1)) as u8;
                (s, e)
            })
            .collect();

        // 1) одиночный 0x86 section_range
        let t = Instant::now();
        for k in 0..ITERS {
            let _ = dev.write(&section_range((k % 250 + 1) as u8, 1, NLED as u8, 10, 20, 30));
        }
        let per_write = t.elapsed().as_secs_f64() * 1000.0 / ITERS as f64;

        // 2) СТАРЫЙ путь: 10 поштучных section_range = полный кадр на 10 зон
        let t = Instant::now();
        for k in 0..ITERS {
            for (zi, &(s, e)) in ranges.iter().enumerate() {
                let _ = dev.write(&section_range(
                    ((k as usize + zi) % 250 + 1) as u8,
                    s,
                    e,
                    (zi * 25) as u8,
                    80,
                    120,
                ));
            }
        }
        let old_frame = t.elapsed().as_secs_f64() * 1000.0 / ITERS as f64;

        // 3) НОВЫЙ путь: 1 SC-кадр на 10 зон
        let mut entries: Vec<(u8, u8, u8, u8, u8)> = ranges
            .iter()
            .enumerate()
            .map(|(zi, &(s, e))| ((zi * 25) as u8, 80u8, 120u8, s, e))
            .collect();
        let mut msgid = 7u8;
        let t = Instant::now();
        for _ in 0..ITERS {
            entries[0].0 = entries[0].0.wrapping_add(1); // менять чтобы не было кэша-нопа
            sc_send(&dev, &mut msgid, &entries);
        }
        let new_frame = t.elapsed().as_secs_f64() * 1000.0 / ITERS as f64;

        let chunks = sync_frame(8, &entries).len();
        let speedup = if new_frame > 0.0 { old_frame / new_frame } else { 0.0 };
        let msg = format!(
            "Латентность HID (среднее из {} итераций):\n\n\
             1 write (0x86): {:.2} мс\n\
             Старый кадр (10 зон = 10 writes): {:.2} мс\n\
             Новый кадр (10 зон = 1 SC, {} чанк): {:.2} мс\n\n\
             Ускорение кадра: {:.1}x",
            ITERS, per_write, old_frame, chunks, new_frame, speedup
        );
        dlog(&msg);
        show_error(&msg);
        return;
    }

    // без аргументов - трей-приложение
    run_tray();
}

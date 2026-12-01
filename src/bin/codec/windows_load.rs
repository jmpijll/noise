//! Sample the named benchmark processes and the NVIDIA device during a timed
//! window. No media, window titles, or unrelated process details are collected.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    io::{BufRead, BufReader},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{FILETIME, HANDLE},
    System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
};

struct Process {
    id: u32,
    handle: OwnedHandle,
}

impl Process {
    fn open(id: u32) -> Result<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) }?;
        // OpenProcess returned a new, owned kernel handle.
        Ok(Self {
            id,
            handle: unsafe { OwnedHandle::from_raw_handle(handle.0) },
        })
    }

    fn cpu_us(&self) -> Result<u64> {
        let (mut creation, mut exit, mut kernel, mut user) = Default::default();
        unsafe {
            GetProcessTimes(
                HANDLE(self.handle.as_raw_handle()),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        }?;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Ok((ticks(kernel) + ticks(user)) / 10)
    }
}

#[derive(Serialize)]
struct CpuInterval {
    end_offset_us: u64,
    elapsed_us: u64,
    process_cpu_us: Vec<u64>,
}

#[derive(Serialize)]
struct GpuSample {
    receipt_offset_us: i64,
    gpu_percent: Option<u32>,
    encoder_percent: Option<u32>,
    decoder_percent: Option<u32>,
    device_memory_mib: Option<u32>,
}

struct GpuMeter {
    child: Child,
    reader: Option<thread::JoinHandle<Vec<GpuSample>>>,
}

impl GpuMeter {
    fn start(start: Instant) -> Result<Self> {
        let mut child = Command::new("nvidia-smi")
            .args([
                "-i",
                "0",
                "--query-gpu=utilization.gpu,utilization.encoder,utilization.decoder,memory.used",
                "--format=csv,noheader,nounits",
                "--loop-ms=1000",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()
            .context("launching NVIDIA utilization sampler")?;
        let stdout = child.stdout.take().expect("piped nvidia-smi stdout");
        let reader = thread::spawn(move || {
            let mut rows = Vec::new();
            for line in BufReader::new(stdout).lines().map_while(|s| s.ok()) {
                let now = Instant::now();
                let values: Vec<_> = line.split(',').map(|v| v.trim().parse().ok()).collect();
                if let [gpu, enc, dec, mem] = values.as_slice() {
                    let us = if now >= start {
                        (now - start).as_micros() as i64
                    } else {
                        -((start - now).as_micros() as i64)
                    };
                    rows.push(GpuSample {
                        receipt_offset_us: us,
                        gpu_percent: *gpu,
                        encoder_percent: *enc,
                        decoder_percent: *dec,
                        device_memory_mib: *mem,
                    });
                }
            }
            rows
        });
        Ok(Self {
            child,
            reader: Some(reader),
        })
    }

    fn stop(&mut self) -> Vec<GpuSample> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reader
            .take()
            .and_then(|r| r.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for GpuMeter {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn sample(start: Instant, end: Instant, ids: &[u32]) -> Result<serde_json::Value> {
    ensure!(end > start && !ids.is_empty(), "empty resource sample");
    let processes = ids
        .iter()
        .map(|&id| Process::open(id))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id)),
        "resource process IDs must be distinct"
    );
    let mut gpu = GpuMeter::start(start);
    let read = || {
        processes
            .iter()
            .map(|p| p.cpu_us())
            .collect::<Result<Vec<_>>>()
    };
    thread::sleep(start.saturating_duration_since(Instant::now()));
    let mut sampled = Instant::now();
    let begin = sampled;
    let mut previous = read()?;
    let first = previous.clone();
    let mut intervals = Vec::new();
    let mut tick = start + Duration::from_secs(1);
    while sampled < end {
        thread::sleep(tick.min(end).saturating_duration_since(Instant::now()));
        let now = Instant::now();
        let next = read()?;
        intervals.push(CpuInterval {
            end_offset_us: (now - start).as_micros() as u64,
            elapsed_us: (now - sampled).as_micros() as u64,
            process_cpu_us: next
                .iter()
                .zip(&previous)
                .map(|(n, p)| n.saturating_sub(*p))
                .collect(),
        });
        previous = next;
        sampled = now;
        tick += Duration::from_secs(1);
    }
    let totals: Vec<_> = processes.iter().zip(previous).zip(first).enumerate().map(|(i,((p,last),first))| {
        let seconds = (last-first) as f64 / 1_000_000.0;
        let role = if ids.len() == 1 { "generated_windows" } else {
            ["viewer","source_a","source_b"].get(i).copied().unwrap_or("source")
        };
        serde_json::json!({"pid":p.id,"role":role,"cpu_seconds":seconds,"average_cpu_cores":seconds/(sampled-begin).as_secs_f64()})
    }).collect();
    let (mut samples, mut gpu_error) = match &mut gpu {
        Ok(gpu) => (gpu.stop(), None),
        Err(err) => (Vec::new(), Some(err.to_string())),
    };
    samples.retain(|r| (0..(end - start).as_micros() as i64).contains(&r.receipt_offset_us));
    if samples.is_empty() && gpu_error.is_none() {
        gpu_error = Some("no device samples received in the measurement interval".into());
    }
    Ok(
        serde_json::json!({"elapsed_seconds":(sampled-begin).as_secs_f64(),"sampling_start_lag_us":(begin-start).as_micros() as u64,
        "processes":totals,"cpu_intervals":intervals,
        "gpu_scope":"whole NVIDIA device 0 (sample receipt time)", "gpu_samples":samples,"gpu_sampler_error":gpu_error}),
    )
}

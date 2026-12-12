import { randomUUID } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';

function docker(args) {
  return execFileSync('docker', args, {
    windowsHide: true,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
  });
}

// Each run owns one named volume and one container. Control uses loopback.
// The ICE candidate must be reachable from Chromium's network interface.
export class ContainerHost {
  constructor(image) {
    this.image = image;
    this.name = 'noise-browser-' + randomUUID();
    this.volume = this.name + '-state';
    this.mount = 'source=' + this.volume + ',target=/data';
    docker(['volume', 'create', this.volume]);
  }

  command(operation) {
    return docker(['run', '--rm', '--network', 'none', '--mount', this.mount,
      this.image, operation, '/data/identity']);
  }

  // testHooks serves the client with its test hooks on (NOISE_WEB_TEST_HOOKS);
  // a production host leaves it unset.
  start({ quicPort, webPort, rtcIp, rtcPort, origin, gpu, videoBudgetKbps, testHooks }) {
    const args = [
      'create', '--name', this.name, '--read-only', '--tmpfs', '/tmp', '--mount', this.mount,
      '-e', 'NOISE_NATIVE_TRANSPORT=' + (process.env.NOISE_NATIVE_TRANSPORT || 'udp'),
      '-e', 'NOISE_TCP_CONGESTION',
      '-p', `127.0.0.1:${quicPort}:47990/${process.env.NOISE_NATIVE_TRANSPORT || 'udp'}`,
      '-p', `127.0.0.1:${webPort}:8080/tcp`,
      '-p', `${rtcIp}:${rtcPort}:47991/udp`,
      '-e', 'NOISE_WEB_HTTP_ADDR=0.0.0.0:8080',
      '-e', 'NOISE_WEB_ORIGINS=' + origin,
      '-e', 'NOISE_RTC_ADDR=0.0.0.0:47991',
      '-e', `NOISE_RTC_PUBLIC_ADDR=${rtcIp}:${rtcPort}`,
    ];
    if (testHooks) args.push('-e', 'NOISE_WEB_TEST_HOOKS=1');
    if (gpu) args.push('--gpus', 'all', '-e', 'NOISE_RENDITION_FFMPEG=/usr/bin/ffmpeg');
    if (videoBudgetKbps != null) args.push('-e', 'NOISE_VIDEO_BUDGET_KBPS=' + videoBudgetKbps);
    docker([...args, this.image]);
    this.created = true;
    return spawn('docker', ['start', '-a', this.name], {
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  }

  close() {
    try {
      if (this.created) docker(['rm', '-f', this.name]);
    } finally {
      docker(['volume', 'rm', this.volume]);
    }
  }
}

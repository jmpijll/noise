using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Media;
using System.Net;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

namespace Noise.Desktop
{
    internal static class DesktopChimes
    {
        static readonly Dictionary<string, byte[]> cache = new Dictionary<string, byte[]>();

        static byte[] BuildTone(double[][] notes)
        {
            const int rate = 48000;
            int totalSamples = 0;
            foreach (var n in notes) {
                int end = (int)Math.Ceiling((n[1] + n[2]) * rate);
                if (end > totalSamples) totalSamples = end;
            }
            totalSamples = Math.Max(totalSamples, rate / 20);
            var pcm = new short[totalSamples];
            foreach (var n in notes) {
                double freq = n[0], startS = n[1], durS = n[2], amp = n[3];
                int s0 = (int)(startS * rate);
                int count = (int)(durS * rate);
                for (int i = 0; i < count && s0 + i < totalSamples; i++) {
                    double t = (double)i / rate;
                    double env = Math.Min(1.0, t / 0.012) * Math.Max(0.0, 1.0 - (t / durS));
                    double v = Math.Sin(2.0 * Math.PI * freq * t) * amp * env;
                    int mixed = pcm[s0 + i] + (int)(v * 32767.0);
                    if (mixed > 32767) mixed = 32767;
                    if (mixed < -32768) mixed = -32768;
                    pcm[s0 + i] = (short)mixed;
                }
            }
            int dataBytes = pcm.Length * 2;
            using (var ms = new MemoryStream(44 + dataBytes))
            using (var bw = new BinaryWriter(ms)) {
                bw.Write(Encoding.ASCII.GetBytes("RIFF"));
                bw.Write(36 + dataBytes);
                bw.Write(Encoding.ASCII.GetBytes("WAVEfmt "));
                bw.Write(16);
                bw.Write((short)1); // PCM
                bw.Write((short)1); // mono
                bw.Write(rate);
                bw.Write(rate * 2);
                bw.Write((short)2);
                bw.Write((short)16);
                bw.Write(Encoding.ASCII.GetBytes("data"));
                bw.Write(dataBytes);
                for (int i = 0; i < pcm.Length; i++) bw.Write(pcm[i]);
                return ms.ToArray();
            }
        }

        public static void Play(string kind, bool enabled)
        {
            if (!enabled) return;
            try {
                byte[] wav;
                lock (cache) {
                    if (!cache.TryGetValue(kind, out wav)) {
                        double[][] notes = null;
                        if (kind == "join") notes = new[] { new[] { 523.25, 0.0, 0.08, 0.16 }, new[] { 659.25, 0.07, 0.11, 0.16 } };
                        else if (kind == "leave") notes = new[] { new[] { 523.25, 0.0, 0.07, 0.14 }, new[] { 392.0, 0.06, 0.11, 0.14 } };
                        else if (kind == "mute") notes = new[] { new[] { 340.0, 0.0, 0.06, 0.12 } };
                        else if (kind == "unmute") notes = new[] { new[] { 480.0, 0.0, 0.06, 0.12 } };
                        else if (kind == "deafen") notes = new[] { new[] { 380.0, 0.0, 0.06, 0.12 }, new[] { 280.0, 0.055, 0.08, 0.12 } };
                        else if (kind == "undeafen") notes = new[] { new[] { 340.0, 0.0, 0.06, 0.12 }, new[] { 520.0, 0.055, 0.08, 0.12 } };
                        if (notes == null) return;
                        wav = BuildTone(notes);
                        cache[kind] = wav;
                    }
                }
                Task.Run(() => {
                    try {
                        using (var ms = new MemoryStream(wav, false))
                        using (var sp = new SoundPlayer(ms))
                            sp.PlaySync();
                    } catch {}
                });
            } catch {}
        }
    }

    internal sealed partial class ChatForm
    {
        [DllImport("user32.dll")] static extern bool RegisterHotKey(IntPtr hWnd, int id, uint fsModifiers, uint vk);
        [DllImport("user32.dll")] static extern bool UnregisterHotKey(IntPtr hWnd, int id);
        [DllImport("user32.dll")] static extern short GetAsyncKeyState(int vKey);

        const int HOTKEY_MUTE = 9001;
        const int HOTKEY_DEAFEN = 9002;
        const uint MOD_CONTROL = 0x0002;
        const uint MOD_SHIFT = 0x0004;

        bool desktopSuperseded;
#if !DESKTOP_TEST
        bool reallyClosing;
#endif
        Panel supersededBanner;
        CancellationTokenSource eventLoopCts;
        PopoverForm soundboardPopover, emojiPopover, gifPopover;
        TableLayoutPanel soundboardDockBar, replyBarPanel;
        Label soundboardDockLabel;
        Label typingLabel, replyBarLabel;
        long? replyingToSeq;
        readonly Dictionary<long, Dictionary<long, DateTime>> desktopTyping = new Dictionary<long, Dictionary<long, DateTime>>();
        readonly HashSet<long> unreadChannelIds = new HashSet<long>();
        DateTime lastTypingSentUtc = DateTime.MinValue;
        ServerEmoji[] serverEmojis = new ServerEmoji[0];
        SoundboardClip[] soundboardClips = new SoundboardClip[0];
        DmChannel[] dmChannels = new DmChannel[0];
        NotifyIcon trayIcon;
        System.Windows.Forms.Timer pttPollTimer;
        bool globalPttDown;
        LinkLabel updateBadge;
        DateTime streamWatchStartedUtc;

        static readonly string[][] StandardDesktopEmojis = new[] {
            new[] { "😀", "grin" }, new[] { "😂", "joy" }, new[] { "🤣", "rofl" }, new[] { "😊", "blush" },
            new[] { "😍", "heart_eyes" }, new[] { "😎", "sunglasses" }, new[] { "🤔", "thinking" }, new[] { "😭", "sob" },
            new[] { "🤯", "mind_blown" }, new[] { "🥳", "party" }, new[] { "🫡", "salute" }, new[] { "💀", "skull" },
            new[] { "👍", "thumbsup" }, new[] { "👎", "thumbsdown" }, new[] { "👏", "clap" }, new[] { "🙌", "raised_hands" },
            new[] { "🙏", "pray" }, new[] { "🤝", "handshake" }, new[] { "💪", "muscle" }, new[] { "👀", "eyes" },
            new[] { "❤️", "heart" }, new[] { "🔥", "fire" }, new[] { "✨", "sparkles" }, new[] { "💯", "100" },
            new[] { "⚡", "zap" }, new[] { "🎉", "tada" }, new[] { "🏆", "trophy" }, new[] { "🚀", "rocket" },
            new[] { "✅", "check" }, new[] { "❌", "x" }, new[] { "🎮", "game" }, new[] { "🎧", "headphones" },
            new[] { "🎤", "mic" }, new[] { "🔊", "loud_sound" }, new[] { "📯", "airhorn" }, new[] { "🎵", "music" },
            new[] { "🍕", "pizza" }, new[] { "☕", "coffee" }, new[] { "🍺", "beer" }, new[] { "🍿", "popcorn" },
        };

        void PlayDesktopChime(string kind)
        {
#if !DESKTOP_TEST
            DesktopChimes.Play(kind, voicePrefs != null && voicePrefs.Chimes);
#endif
        }

        void ApplyVoiceDsp()
        {
            if (microphone != null) {
                microphone.Command("dsp " + (voicePrefs.NoiseSuppression ? "1 " : "0 ") + voicePrefs.NoiseGateDb);
            }
        }

        void HandleSpeakingEvent(MediaWorker worker, string payload)
        {
            bool changed = false;
            if (worker == microphone) {
                bool on = payload.Trim() == "1";
                if (on) changed = speakingMembers.Add(ownMemberId);
                else changed = speakingMembers.Remove(ownMemberId);
            } else if (worker == output) {
                var nextRemote = new HashSet<long>();
                if (!String.IsNullOrWhiteSpace(payload)) {
                    foreach (var tok in payload.Split(',')) {
                        byte tid;
                        if (!Byte.TryParse(tok.Trim(), out tid)) continue;
                        var tr = liveMedia.FirstOrDefault(t => t.track == tid && t.audio_kind == "microphone");
                        if (tr != null && tr.member_id != ownMemberId) nextRemote.Add(tr.member_id);
                    }
                }
                foreach (var old in speakingMembers.Where(id => id != ownMemberId).ToArray()) {
                    if (!nextRemote.Contains(old)) { speakingMembers.Remove(old); changed = true; }
                }
                foreach (var id in nextRemote) {
                    if (speakingMembers.Add(id)) changed = true;
                }
            }
            if (changed) RepaintSpeakingIndicators();
        }

        void RepaintSpeakingIndicators()
        {
            if (IsDisposed) return;
            tiles.Invalidate(true);
            onlineTree.Invalidate();
            channels.Invalidate();
        }

        void ScheduleMediaReconnect(bool isMic, int delayMs)
        {
            var room = mediaRoom;
            string path = membership;
            Task.Delay(delayMs).ContinueWith(_ => {
                if (IsDisposed || !IsHandleCreated) return;
                try {
                    BeginInvoke(new Action(() => {
                        if (IsDisposed || !voiceConnected || desktopSuperseded || membership != path || mediaRoom != room) return;
                        if (isMic && microphone == null && inputDevice != null) {
                            try { StartMicrophone(); } catch {}
                        } else if (!isMic && output == null) {
                            try { RefreshOutput(); } catch {}
                        }
                    }));
                } catch (InvalidOperationException) {}
            });
        }

        // --- Global Hotkeys + System Tray + WM_DPICHANGED ---
        void InitDesktopEnhancements()
        {
#if !DESKTOP_TEST
            InitSystemTray();
            pttPollTimer = new System.Windows.Forms.Timer { Interval = 40 };
            pttPollTimer.Tick += (s, e) => PollGlobalPtt();
            pttPollTimer.Start();
            HandleCreated += (s, e) => RegisterDesktopHotkeys();
            HandleDestroyed += (s, e) => UnregisterDesktopHotkeys();
            if (IsHandleCreated) RegisterDesktopHotkeys();
            CheckForDesktopUpdateAsync();
#endif
        }

        void RegisterDesktopHotkeys()
        {
            try { RegisterHotKey(Handle, HOTKEY_MUTE, MOD_CONTROL | MOD_SHIFT, (uint)Keys.M); } catch {}
            try { RegisterHotKey(Handle, HOTKEY_DEAFEN, MOD_CONTROL | MOD_SHIFT, (uint)Keys.D); } catch {}
        }

        void UnregisterDesktopHotkeys()
        {
            try { UnregisterHotKey(Handle, HOTKEY_MUTE); } catch {}
            try { UnregisterHotKey(Handle, HOTKEY_DEAFEN); } catch {}
        }

        void PollGlobalPtt()
        {
            if (!voiceConnected || !pushToTalk || deafened || microphone == null) {
                if (globalPttDown) { globalPttDown = false; ReleaseTalk(); }
                return;
            }
            int vk = voicePrefs != null && voicePrefs.PttKey > 0 ? voicePrefs.PttKey : (int)Keys.RControlKey;
            bool down = (GetAsyncKeyState(vk) & 0x8000) != 0;
            if (down != globalPttDown) {
                globalPttDown = down;
                talking = down;
                TransmitVoice();
            }
        }

        void InitSystemTray()
        {
            try {
                var menu = new ContextMenuStrip();
                menu.Items.Add("Show Noise", null, (s, e) => RestoreFromTray());
                menu.Items.Add("Mute / Unmute Mic (Ctrl+Shift+M)", null, (s, e) => ToggleGlobalMute());
                menu.Items.Add("Deafen / Undeafen (Ctrl+Shift+D)", null, (s, e) => SetDeafened(!deafened));
                menu.Items.Add(new ToolStripSeparator());
                menu.Items.Add("Exit Noise", null, (s, e) => {
#if !DESKTOP_TEST
                    reallyClosing = true;
#endif
                    Close();
                });
                trayIcon = new NotifyIcon {
                    Icon = Icon,
                    Text = "Noise",
                    Visible = true,
                    ContextMenuStrip = menu
                };
                trayIcon.DoubleClick += (s, e) => RestoreFromTray();
            } catch {}
        }

        void RestoreFromTray()
        {
            Show();
            if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
            Activate();
        }

        void ToggleGlobalMute()
        {
            if (!voiceConnected || deafened) return;
            if (microphone == null) {
                try {
                    if (inputDevice == null) inputDevice = "default";
                    muted = false; StartMicrophone();
                } catch {}
            } else if (!pushToTalk) {
                muted = !muted;
                PlayDesktopChime(muted ? "mute" : "unmute");
                TransmitVoice();
            }
            RefreshMediaButtons();
        }

        protected override void OnFormClosing(FormClosingEventArgs e)
        {
#if !DESKTOP_TEST
            if (!reallyClosing && e.CloseReason == CloseReason.UserClosing && voicePrefs != null && voicePrefs.MinimizeToTray && trayIcon != null) {
                e.Cancel = true;
                Hide();
                return;
            }
#endif
            base.OnFormClosing(e);
        }

        void DisposeDesktopEnhancements()
        {
            StopDesktopEventLoop();
            if (pttPollTimer != null) { pttPollTimer.Stop(); pttPollTimer.Dispose(); pttPollTimer = null; }
            UnregisterDesktopHotkeys();
            if (trayIcon != null) { trayIcon.Visible = false; trayIcon.Dispose(); trayIcon = null; }
            client.Dispose();
        }

        [StructLayout(LayoutKind.Sequential)]
        struct RECT { public int Left, Top, Right, Bottom; }

        protected override void WndProc(ref System.Windows.Forms.Message m)
        {
            const int WM_HOTKEY = 0x0312;
            const int WM_DPICHANGED = 0x02E0;
            if (m.Msg == WM_HOTKEY) {
                int id = m.WParam.ToInt32();
                if (id == HOTKEY_MUTE) ToggleGlobalMute();
                else if (id == HOTKEY_DEAFEN) SetDeafened(!deafened);
                return;
            }
            if (m.Msg == WM_DPICHANGED && m.LParam != IntPtr.Zero) {
                uint newDpi = (uint)(m.WParam.ToInt64() & 0xFFFF);
                if (Dpi.UpdateFactor(newDpi)) {
                    DesktopLog.Write("dpi", "WM_DPICHANGED dpi=" + newDpi + " scale=" + Dpi.Factor.ToString("0.##", System.Globalization.CultureInfo.InvariantCulture));
                    try {
                        var suggested = (RECT)Marshal.PtrToStructure(m.LParam, typeof(RECT));
                        Bounds = Rectangle.FromLTRB(suggested.Left, suggested.Top, suggested.Right, suggested.Bottom);
                        PerformLayout();
                        Invalidate(true);
                    } catch {}
                }
                m.Result = IntPtr.Zero;
                return;
            }
            base.WndProc(ref m);
        }

        static bool IsLaunchOnStartupEnabled()
        {
            try {
                using (var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Run", false))
                    return key != null && key.GetValue("Noise") != null;
            } catch { return false; }
        }

        static void SetLaunchOnStartup(bool enable)
        {
            try {
                using (var key = Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Run", true)) {
                    if (key == null) return;
                    if (enable) key.SetValue("Noise", "\"" + Application.ExecutablePath + "\"");
                    else key.DeleteValue("Noise", false);
                }
            } catch {}
        }

        // --- Superseded Takeover Banner + Real-Time Push Event Loop ---
        Panel BuildSupersededBanner()
        {
            var bar = new BufferedPanel { Dock = DockStyle.Top, Height = Dpi.S(38), Visible = false, Padding = Dpi.Pad(14, 4, 14, 5) };
            bar.Paint += (s, e) => {
                if (palette == null) return;
                using (var pen = new Pen(Palette.Mix(palette.Canvas, palette.Danger, 0.35)))
                    e.Graphics.DrawLine(pen, 0, bar.Height - 1, bar.Width, bar.Height - 1);
            };
            var flow = new BufferedTablePanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1, Margin = Padding.Empty };
            flow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            flow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            var msg = new Label {
                Text = "Active on another device · Voice and live updates are paused here.",
                AutoSize = false, Dock = DockStyle.Fill, AutoEllipsis = true,
                TextAlign = ContentAlignment.MiddleLeft, UseMnemonic = false, Font = fontSmall, Margin = Dpi.Pad(0, 0, 10, 0)
            };
            var btn = new EntryButton { Text = "Switch here", Tag = "primary", AutoSize = true, Padding = Dpi.Pad(10, 2, 10, 2), Margin = Padding.Empty, CompactRadius = true };
            btn.Click += async (s, e) => await TakeOverDesktop();
            flow.Controls.Add(msg, 0, 0);
            flow.Controls.Add(btn, 1, 0);
            bar.Controls.Add(flow);
            supersededBanner = bar;
            return bar;
        }

        void EnterDesktopSuperseded()
        {
            if (desktopSuperseded) return;
            desktopSuperseded = true;
            StopDesktopEventLoop();
            ClearRoom();
            if (supersededBanner != null) {
                var tint = palette == null ? Color.DarkRed : Palette.Mix(palette.Canvas, palette.Danger, 0.20);
                PaintControls(supersededBanner, tint);
                supersededBanner.Visible = true;
            }
            status.Text = "Active on another device. Click Switch here to resume.";
        }

        async Task TakeOverDesktop()
        {
            if (membership == null) return;
            desktopSuperseded = false;
            if (supersededBanner != null) supersededBanner.Visible = false;
            await RefreshOnlineMembers(true);
            if (!desktopSuperseded && membership != null) {
                StartDesktopEventLoop(membership, rosterSession);
                await BackgroundRefresh();
            }
        }

        void StopDesktopEventLoop()
        {
            var cts = eventLoopCts;
            eventLoopCts = null;
            if (cts != null) {
                try { cts.Cancel(); } catch {}
                cts.Dispose();
            }
        }

        void StartDesktopEventLoop(string path, int session)
        {
            StopDesktopEventLoop();
            if (String.IsNullOrEmpty(path) || desktopSuperseded) return;
            var cts = new CancellationTokenSource();
            eventLoopCts = cts;
            Task.Run(async () => {
                ulong seq = 0;
                while (!cts.IsCancellationRequested) {
                    bool failed = false;
                    try {
                        var reply = await client.WaitEvents(path, seq, 10000, cts.Token).ConfigureAwait(false);
                        if (cts.IsCancellationRequested || reply == null) break;
                        seq = reply.seq;
                        var events = reply.events;
                        if (events == null || events.Length == 0) continue;
                        if (!IsDisposed && IsHandleCreated) {
                            BeginInvoke(new Action(() => HandleDesktopPushEvents(path, session, events)));
                        }
                    } catch (OperationCanceledException) {
                        break;
                    } catch (SessionEnded) {
                        break;
                    } catch (Exception) {
                        failed = true;
                    }
                    if (failed) {
                        try { await Task.Delay(2500, cts.Token).ConfigureAwait(false); } catch { break; }
                    }
                }
            });
        }

        async void HandleDesktopPushEvents(string path, int session, ServerEventDto[] events)
        {
            if (IsDisposed || session != rosterSession || membership != path || desktopSuperseded) return;
            bool needChannels = false, needRoom = false, needSupersededCheck = false;
            var chatChannels = new HashSet<long>();
            foreach (var ev in events) {
                if (ev == null) continue;
                if (ev.kind == "chat" && ev.channel_id.HasValue) chatChannels.Add(ev.channel_id.Value);
                else if (ev.kind == "presence" || ev.kind == "soundboard") needRoom = true;
                else if (ev.kind == "channels" || ev.kind == "members") needChannels = true;
                else if (ev.kind == "typing" && ev.channel_id.HasValue && ev.member_id.HasValue && ev.member_id.Value != ownMemberId) {
                    Dictionary<long, DateTime> map;
                    if (!desktopTyping.TryGetValue(ev.channel_id.Value, out map)) {
                        map = new Dictionary<long, DateTime>();
                        desktopTyping[ev.channel_id.Value] = map;
                    }
                    map[ev.member_id.Value] = DateTime.UtcNow.AddSeconds(5);
                    if (selected != null && selected.channel_id == ev.channel_id.Value) UpdateDesktopTypingBar();
                } else if (ev.kind == "superseded" && ev.member_id.HasValue && ev.member_id.Value == ownMemberId) {
                    needSupersededCheck = true;
                }
            }
            if (needSupersededCheck) await RefreshOnlineMembers(false);
            if (desktopSuperseded) return;
            if (needChannels) {
                if (!busy && !backgroundRefreshing) await BackgroundRefresh();
                return;
            }
            if (needRoom && mediaRoom != null) {
                try { await LoadRoom(); } catch {}
            }
            foreach (var chId in chatChannels) {
                if (selected != null && selected.channel_id == chId && !viewingVoice) {
                    try {
                        await LoadPage();
                        if (page != null && page.messages != null && page.messages.Length > 0 && !Focused && currentMember != null) {
                            var last = page.messages[page.messages.Length - 1];
                            if (last.author_id != ownMemberId && last.body != null &&
                                last.body.IndexOf("@" + currentMember.display_name, StringComparison.OrdinalIgnoreCase) >= 0) {
                                Dpi.FlashTaskbar(this);
                            }
                        }
                    } catch {}
                } else {
                    unreadChannelIds.Add(chId);
                    channels.Invalidate();
                }
            }
        }

        // --- Direct Messages ---
        async Task OpenDirectMessage(long memberId)
        {
            if (membership == null || desktopSuperseded) return;
            try {
                var dm = await client.Call<DmChannel>(membership, "account", new { op = "open_dm", member_id = memberId });
                if (dm == null || IsDisposed) return;
                await RefreshHost();
                var ch = dmChannels.FirstOrDefault(d => d.channel_id == dm.channel_id);
                var target = new Channel {
                    channel_id = dm.channel_id,
                    kind = "text",
                    name = ch != null ? ch.peer_name : (dm.peer_name ?? (members.ContainsKey(memberId) ? members[memberId] : "Direct Message")),
                    accessible = true,
                    @private = true,
                    is_dm = true,
                    peer_id = memberId
                };
                SelectChannel(target);
                SelectViewedNode(target);
                await LoadPage();
            } catch (Exception ex) { status.Text = ex.Message; }
        }

        // --- Soundboard Dock Bar & Popover ---
        Control BuildSoundboardDockBar()
        {
            soundboardDockBar = new BufferedTablePanel { Dock = DockStyle.Top, AutoSize = true, Visible = false, ColumnCount = 2, RowCount = 1, Margin = Dpi.Pad(0, 0, 0, 5), Padding = Dpi.Pad(6, 3, 6, 3), Tag = "card" };
            ((TableLayoutPanel)soundboardDockBar).ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            ((TableLayoutPanel)soundboardDockBar).ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            soundboardDockLabel = LabelFor("");
            soundboardDockLabel.Font = fontMicroBold;
            soundboardDockLabel.AutoEllipsis = true;
            soundboardDockLabel.Margin = Padding.Empty;
            var stopBtn = new ChromeButton("Stop") { Height = Dpi.S(22), Padding = Dpi.Pad(6, 0, 6, 0) };
            stopBtn.Click += async (s, e) => {
                if (membership == null || mediaRoom == null) return;
                try { await client.Call<object>(membership, "soundboard", new { op = "stop", channel_id = mediaRoom.channel_id }); } catch {}
            };
            soundboardDockBar.Controls.Add(soundboardDockLabel, 0, 0);
            soundboardDockBar.Controls.Add(stopBtn, 1, 0);
            return soundboardDockBar;
        }

        void RefreshSoundboardDockBar()
        {
            if (soundboardDockBar == null) return;
            bool show = voiceConnected && activeSoundboard != null;
            soundboardDockBar.Visible = show;
            if (show) {
                soundboardDockLabel.Text = (activeSoundboard.emoji ?? "🔊") + " " + activeSoundboard.name;
            }
        }

        void CloseExtrasPopovers()
        {
            CloseServerMenuPopover();
            if (soundboardPopover != null && !soundboardPopover.IsDisposed) soundboardPopover.Close();
            if (emojiPopover != null && !emojiPopover.IsDisposed) emojiPopover.Close();
            if (gifPopover != null && !gifPopover.IsDisposed) gifPopover.Close();
        }

        async void ToggleSoundboardPopover(Control anchor)
        {
            if (soundboardPopover != null && !soundboardPopover.IsDisposed) { soundboardPopover.Close(); return; }
            if (membership == null || mediaRoom == null) return;
            try {
                var list = await client.Call<SoundboardListReply>(membership, "account", new { op = "list_soundboard" });
                soundboardClips = list != null && list.clips != null ? list.clips : new SoundboardClip[0];
            } catch { soundboardClips = new SoundboardClip[0]; }
            if (IsDisposed || anchor.IsDisposed) return;

            var d = new PopoverForm(this) { Text = "Soundboard", Font = Font };
            var box = Stack();
            box.Dock = DockStyle.None;
            box.Location = new Point(Dpi.S(12), Dpi.S(10));
            box.MinimumSize = new Size(Dpi.S(290), 0);
            box.MaximumSize = new Size(Dpi.S(290), 0);

            var head = new BufferedTablePanel { ColumnCount = 3, RowCount = 1, AutoSize = true, Dock = DockStyle.Top, Margin = Dpi.Pad(0, 0, 0, 8) };
            head.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            head.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            head.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            var title = WorkspaceLabel("Soundboard", true);
            var stopBtn = ButtonFor("Stop");
            stopBtn.Click += async (s, e) => {
                if (membership != null && mediaRoom != null)
                    try { await client.Call<object>(membership, "soundboard", new { op = "stop", channel_id = mediaRoom.channel_id }); } catch {}
            };
            var uploadBtn = ButtonFor("Upload WAV…");
            uploadBtn.Click += async (s, e) => { d.Close(); await UploadSoundboardWavAsync(); };
            head.Controls.Add(title, 0, 0);
            head.Controls.Add(stopBtn, 1, 0);
            head.Controls.Add(uploadBtn, 2, 0);
            Append(box, head);

            if (soundboardClips.Length == 0) {
                var empty = LabelFor("No clips yet. Click Upload WAV… to add any sound (no duration limit).");
                empty.MaximumSize = new Size(Dpi.S(280), 0);
                empty.Tag = "muted";
                Append(box, empty);
            } else {
                var flow = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = true, MaximumSize = new Size(Dpi.S(290), Dpi.S(260)), AutoScroll = true };
                foreach (var clip in soundboardClips) {
                    var c = clip;
                    int secs = (int)Math.Max(0, Math.Round(c.duration_ms / 1000.0));
                    string dur = secs >= 60 ? (secs / 60) + ":" + (secs % 60).ToString("00") : secs + "s";
                    var b = ButtonFor((c.emoji ?? "🔊") + " " + c.name + " (" + dur + ")");
                    b.Margin = Dpi.Pad(0, 0, 6, 6);
                    b.Click += async (s, e) => {
                        if (membership == null || mediaRoom == null) return;
                        try {
                            await client.Call<object>(membership, "soundboard", new { op = "play", channel_id = mediaRoom.channel_id, clip_id = c.clip_id });
                        } catch (Exception ex) { status.Text = ex.Message; }
                    };
                    flow.Controls.Add(b);
                }
                Append(box, flow);
            }
            d.Controls.Add(box);
            PaintControls(d, palette.Raised);
            d.Deactivate += (s, e) => { if (d.Visible) d.Close(); };
            d.Disposed += (s, e) => { if (soundboardPopover == d) { soundboardPopover = null; if (!IsDisposed) RefreshVoiceDock(); } };
            soundboardPopover = d;
            var handle = d.Handle; d.PerformLayout(); AnchorVoicePopover(d, anchor);
            d.Show(this); AnchorVoicePopover(d, anchor);
        }

        async Task UploadSoundboardWavAsync()
        {
            if (membership == null) return;
            using (var ofd = new OpenFileDialog { Title = "Choose WAV audio clip (no duration limit)", Filter = "WAV audio (*.wav)|*.wav" }) {
                if (ofd.ShowDialog(this) != DialogResult.OK) return;
                string defaultName = Path.GetFileNameWithoutExtension(ofd.FileName);
                if (defaultName.Length > 48) defaultName = defaultName.Substring(0, 48);
                string clipName = PromptText("Soundboard clip name", "Enter a name for this clip:", defaultName);
                if (String.IsNullOrWhiteSpace(clipName)) return;
                status.Text = "Encoding soundboard clip to Opus…";
                try {
                    byte[] opusStream = await client.EncodeSoundboardWav(ofd.FileName);
                    int frames = 0;
                    int pos = 0;
                    while (pos + 2 <= opusStream.Length) {
                        int len = opusStream[pos] | (opusStream[pos + 1] << 8);
                        if (len <= 0 || pos + 2 + len > opusStream.Length) break;
                        pos += 2 + len;
                        frames++;
                    }
                    long durMs = (long)frames * 20;
                    var began = await client.Call<SoundboardBeginReply>(membership, "account", new {
                        op = "begin_soundboard_upload", name = clipName.Trim(), emoji = "🔊", volume = 100, duration_ms = durMs
                    });
                    const int maxChunk = 48 * 1024;
                    int offset = 0, idx = 0;
                    while (offset < opusStream.Length) {
                        int end = offset;
                        while (end + 2 <= opusStream.Length) {
                            int len = opusStream[end] | (opusStream[end + 1] << 8);
                            if (len <= 0 || end + 2 + len > opusStream.Length) break;
                            if (end > offset && (end - offset) + 2 + len > maxChunk) break;
                            end += 2 + len;
                        }
                        if (end == offset) break;
                        var slice = new byte[end - offset];
                        Buffer.BlockCopy(opusStream, offset, slice, 0, slice.Length);
                        status.Text = "Uploading soundboard chunk " + (idx + 1) + "…";
                        await client.Call<object>(membership, "account", new {
                            op = "upload_soundboard_chunk", clip_id = began.clip_id, chunk_index = idx, data_b64 = Convert.ToBase64String(slice)
                        });
                        offset = end;
                        idx++;
                    }
                    await client.Call<object>(membership, "account", new {
                        op = "commit_soundboard_upload", clip_id = began.clip_id, frame_count = frames, duration_ms = durMs
                    });
                    status.Text = "Soundboard clip \"" + clipName.Trim() + "\" uploaded.";
                } catch (Exception ex) {
                    status.Text = "Soundboard upload failed: " + ex.Message;
                }
            }
        }

        // --- Rich Chat: Typing Bar, Reply Bar, Emoji/GIF Pickers, Context Menu, Links ---
        Panel BuildChatExtrasStrip()
        {
            var container = new BufferedPanel { Dock = DockStyle.Top, AutoSize = true, Margin = Padding.Empty };
            typingLabel = LabelFor("");
            typingLabel.Font = fontMicro;
            typingLabel.Tag = "muted";
            typingLabel.Visible = false;
            typingLabel.Dock = DockStyle.Top;
            typingLabel.Padding = Dpi.Pad(16, 2, 16, 2);

            replyBarPanel = new BufferedTablePanel { Dock = DockStyle.Top, AutoSize = true, Visible = false, ColumnCount = 2, RowCount = 1, Padding = Dpi.Pad(14, 4, 14, 4), Tag = "card" };
            ((TableLayoutPanel)replyBarPanel).ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            ((TableLayoutPanel)replyBarPanel).ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            replyBarLabel = LabelFor("");
            replyBarLabel.Font = fontSmall;
            var cancelReply = new ChromeButton("Cancel") { Height = Dpi.S(22) };
            cancelReply.Click += (s, e) => SetDesktopReply(null);
            replyBarPanel.Controls.Add(replyBarLabel, 0, 0);
            replyBarPanel.Controls.Add(cancelReply, 1, 0);

            container.Controls.Add(replyBarPanel);
            container.Controls.Add(typingLabel);
            return container;
        }

        void SetDesktopReply(Message msg)
        {
            if (msg == null) {
                replyingToSeq = null;
                if (replyBarPanel != null) replyBarPanel.Visible = false;
                return;
            }
            replyingToSeq = msg.seq;
            string who = msg.author_id.HasValue && members.ContainsKey(msg.author_id.Value) ? members[msg.author_id.Value] : "Member";
            string preview = String.IsNullOrEmpty(msg.body) ? "[attachment]" : (msg.body.Length > 70 ? msg.body.Substring(0, 70) + "…" : msg.body);
            if (replyBarLabel != null) replyBarLabel.Text = "Replying to " + who + ": " + preview;
            if (replyBarPanel != null) replyBarPanel.Visible = true;
            compose.Focus();
        }

        void UpdateDesktopTypingBar()
        {
            if (typingLabel == null) return;
            if (selected == null || viewingVoice) { typingLabel.Visible = false; return; }
            Dictionary<long, DateTime> map;
            if (!desktopTyping.TryGetValue(selected.channel_id, out map)) { typingLabel.Visible = false; return; }
            var now = DateTime.UtcNow;
            var names = new List<string>();
            foreach (var kv in map.ToArray()) {
                if (kv.Value <= now) { map.Remove(kv.Key); continue; }
                names.Add(members.ContainsKey(kv.Key) ? members[kv.Key] : "Someone");
            }
            if (names.Count == 0) { typingLabel.Visible = false; return; }
            typingLabel.Text = names.Count == 1 ? names[0] + " is typing…" : String.Join(", ", names.Take(2)) + " are typing…";
            typingLabel.Visible = true;
        }

        void NotifyDesktopTyping()
        {
            if (membership == null || selected == null || desktopSuperseded) return;
            var now = DateTime.UtcNow;
            if ((now - lastTypingSentUtc).TotalSeconds < 3.0) return;
            lastTypingSentUtc = now;
            string path = membership;
            long ch = selected.channel_id;
            Task.Run(async () => {
                try { await client.Call<object>(path, "typing", new { op = "set", channel_id = ch }).ConfigureAwait(false); } catch {}
            });
        }

        void SetupFeedExtras()
        {
            feed.DetectUrls = true;
            feed.LinkClicked += async (s, e) => {
                if (String.IsNullOrEmpty(e.LinkText) || !e.LinkText.StartsWith("https://", StringComparison.OrdinalIgnoreCase)) return;
                if (System.Text.RegularExpressions.Regex.IsMatch(e.LinkText, @"\.(gif|webp|png|jpe?g)(\?[^#\s]*)?(#.*)?$", System.Text.RegularExpressions.RegexOptions.IgnoreCase)) {
                    await OpenUrlLightbox(e.LinkText);
                    return;
                }
                try { Process.Start(new ProcessStartInfo(e.LinkText) { UseShellExecute = true }); } catch {}
            };
            var ctx = new ContextMenuStrip();
            ctx.Opening += (s, e) => {
                ctx.Items.Clear();
                if (page == null || page.messages == null || page.messages.Length == 0 || selected == null) { e.Cancel = true; return; }
                var latest = page.messages[page.messages.Length - 1];
                var recent = page.messages.Reverse().Take(6).ToArray();
                var replyMenu = new ToolStripMenuItem("Reply to message");
                foreach (var m in recent) {
                    var msg = m;
                    string who = msg.author_id.HasValue && members.ContainsKey(msg.author_id.Value) ? members[msg.author_id.Value] : "Member";
                    string snip = String.IsNullOrEmpty(msg.body) ? "[attachment]" : (msg.body.Length > 36 ? msg.body.Substring(0, 36) + "…" : msg.body);
                    replyMenu.DropDownItems.Add(who + ": " + snip, null, (s2, e2) => SetDesktopReply(msg));
                }
                ctx.Items.Add(replyMenu);

                var reactMenu = new ToolStripMenuItem("React to latest");
                foreach (var em in new[] { "👍", "❤️", "😂", "🔥", "🎉", "👀" }) {
                    string glyph = em;
                    reactMenu.DropDownItems.Add(glyph, null, async (s2, e2) => {
                        try {
                            await client.Call<object>(membership, "history", new { op = "toggle_reaction", channel_id = selected.channel_id, message_id = latest.message_id, emoji = glyph });
                            await LoadPage();
                        } catch (Exception ex) { status.Text = ex.Message; }
                    });
                }
                ctx.Items.Add(reactMenu);

                var ownRecent = recent.FirstOrDefault(m => m.author_id == ownMemberId);
                if (ownRecent != null) {
                    ctx.Items.Add("Edit my latest message…", null, async (s2, e2) => {
                        string edited = PromptText("Edit message", "Update message text:", ownRecent.body ?? "");
                        if (String.IsNullOrWhiteSpace(edited) || edited == ownRecent.body) return;
                        try {
                            await client.Call<object>(membership, "history", new { op = "edit_message", channel_id = selected.channel_id, message_id = ownRecent.message_id, body = edited });
                            await LoadPage();
                        } catch (Exception ex) { status.Text = ex.Message; }
                    });
                }
                bool isMod = currentMember != null && (currentMember.rank == "owner" || currentMember.rank == "moderator");
                if (latest.author_id == ownMemberId || isMod) {
                    ctx.Items.Add("Delete latest message", null, async (s2, e2) => {
                        try {
                            await client.Call<object>(membership, "history", new { op = "delete_message", channel_id = selected.channel_id, message_id = latest.message_id });
                            await LoadPage();
                        } catch (Exception ex) { status.Text = ex.Message; }
                    });
                }
            };
            feed.ContextMenuStrip = ctx;
        }

        async void ToggleDesktopEmojiPicker(Control anchor)
        {
            if (emojiPopover != null && !emojiPopover.IsDisposed) { emojiPopover.Close(); return; }
            if (membership != null) {
                try {
                    var res = await client.Call<EmojiListReply>(membership, "account", new { op = "list_emojis" });
                    serverEmojis = res != null && res.emojis != null ? res.emojis : new ServerEmoji[0];
                } catch {}
            }
            var d = new PopoverForm(this) { Text = "Emojis", Font = Font };
            var box = Stack();
            box.Dock = DockStyle.None;
            box.Location = new Point(Dpi.S(10), Dpi.S(10));
            box.MinimumSize = new Size(Dpi.S(290), 0);
            box.MaximumSize = new Size(Dpi.S(290), 0);
            Append(box, WorkspaceLabel("Emojis", true));
            if (serverEmojis.Length > 0) {
                var srvFlow = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = true, MaximumSize = new Size(Dpi.S(290), 0) };
                foreach (var se in serverEmojis) {
                    string code = ":" + se.name + ":";
                    var b = ButtonFor(code);
                    b.Margin = Dpi.Pad(0, 0, 4, 4);
                    b.Click += (s, e) => { InsertComposeText(code + " "); d.Close(); };
                    srvFlow.Controls.Add(b);
                }
                Append(box, srvFlow);
            }
            var flow = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = true, MaximumSize = new Size(Dpi.S(290), Dpi.S(220)), AutoScroll = true };
            foreach (var pair in StandardDesktopEmojis) {
                string glyph = pair[0];
                var b = ButtonFor(glyph);
                b.Font = new Font("Segoe UI Emoji", 11f);
                b.Margin = Dpi.Pad(0, 0, 3, 3);
                b.Padding = Dpi.Pad(4, 1, 4, 1);
                b.Click += (s, e) => { InsertComposeText(glyph); d.Close(); };
                flow.Controls.Add(b);
            }
            Append(box, flow);
            d.Controls.Add(box);
            PaintControls(d, palette.Raised);
            d.Deactivate += (s, e) => { if (d.Visible) d.Close(); };
            d.Disposed += (s, e) => { if (emojiPopover == d) emojiPopover = null; };
            emojiPopover = d;
            var handle = d.Handle; d.PerformLayout(); AnchorVoicePopover(d, anchor);
            d.Show(this); AnchorVoicePopover(d, anchor);
        }

        string DesktopGifsPath { get { return Path.Combine(profiles, "favorite-gifs.json"); } }

        List<string> LoadDesktopGifs()
        {
            try {
                if (File.Exists(DesktopGifsPath)) {
                    var arr = new JavaScriptSerializer().Deserialize<string[]>(File.ReadAllText(DesktopGifsPath));
                    if (arr != null) return arr.ToList();
                }
            } catch {}
            return new List<string>();
        }

        void SaveDesktopGif(string url)
        {
            var list = LoadDesktopGifs();
            if (!list.Contains(url)) {
                list.Insert(0, url);
                if (list.Count > 60) list.RemoveRange(60, list.Count - 60);
                try { SaveLocalJson(DesktopGifsPath, list.ToArray()); } catch {}
            }
        }

        void ToggleDesktopGifPicker(Control anchor)
        {
            if (gifPopover != null && !gifPopover.IsDisposed) { gifPopover.Close(); return; }
            var d = new PopoverForm(this) { Text = "GIFs", Font = Font };
            var box = Stack();
            box.Dock = DockStyle.None;
            box.Location = new Point(Dpi.S(10), Dpi.S(10));
            box.MinimumSize = new Size(Dpi.S(290), 0);
            box.MaximumSize = new Size(Dpi.S(290), 0);
            Append(box, WorkspaceLabel("GIFs", true));

            var urlInput = new PlaceholderTextBox { Placeholder = "Paste HTTPS .gif URL…", Dock = DockStyle.Top };
            Append(box, urlInput);
            var row = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, Margin = Dpi.Pad(0, 6, 0, 8) };
            var sendUrl = ButtonFor("Send GIF URL");
            sendUrl.Click += async (s, e) => {
                string u = urlInput.Text.Trim();
                if (!u.StartsWith("https://", StringComparison.OrdinalIgnoreCase)) return;
                SaveDesktopGif(u);
                d.Close();
                compose.Text = u;
                await Act(SendMessage);
            };
            var uploadGif = ButtonFor("Upload .gif file…");
            uploadGif.Click += (s, e) => {
                d.Close();
                using (var ofd = new OpenFileDialog { Title = "Choose animated GIF", Filter = "GIF / WebP (*.gif;*.webp)|*.gif;*.webp" }) {
                    if (ofd.ShowDialog(this) == DialogResult.OK) {
                        try { StageFiles(new[] { ofd.FileName }); } catch (Exception ex) { status.Text = ex.Message; }
                    }
                }
            };
            row.Controls.Add(sendUrl);
            row.Controls.Add(uploadGif);
            Append(box, row);

            var favs = LoadDesktopGifs();
            if (favs.Count > 0) {
                Append(box, WorkspaceLabel("Favorites", false));
                var favFlow = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = true, MaximumSize = new Size(Dpi.S(290), Dpi.S(160)), AutoScroll = true };
                foreach (var u in favs.Take(12)) {
                    string gifUrl = u;
                    string label = gifUrl.Split('/').LastOrDefault() ?? "GIF";
                    if (label.Length > 26) label = label.Substring(0, 26) + "…";
                    var b = ButtonFor("🎬 " + label);
                    b.Margin = Dpi.Pad(0, 0, 4, 4);
                    b.Click += async (s, e) => { d.Close(); compose.Text = gifUrl; await Act(SendMessage); };
                    favFlow.Controls.Add(b);
                }
                Append(box, favFlow);
            }

            d.Controls.Add(box);
            PaintControls(d, palette.Raised);
            d.Deactivate += (s, e) => { if (d.Visible) d.Close(); };
            d.Disposed += (s, e) => { if (gifPopover == d) gifPopover = null; };
            gifPopover = d;
            var handle = d.Handle; d.PerformLayout(); AnchorVoicePopover(d, anchor);
            d.Show(this); AnchorVoicePopover(d, anchor);
        }

        void InsertComposeText(string text)
        {
            if (compose.ReadOnly || !compose.Enabled) return;
            int pos = compose.SelectionStart;
            compose.Text = compose.Text.Insert(pos, text);
            compose.SelectionStart = pos + text.Length;
            compose.Focus();
        }

        string PromptText(string title, string label, string initial)
        {
            using (var d = new Form { Text = title, Font = Font, AutoScaleMode = AutoScaleMode.None, StartPosition = FormStartPosition.CenterParent,
                FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false, ClientSize = Dpi.Sz(390, 184) }) {
                var layout = Stack(); layout.Padding = Dpi.Pad(20, 14, 20, 16);
                var head = Grid(2, 1); head.AutoSize = true; head.Dock = DockStyle.Top; head.Margin = Dpi.Pad(0, 0, 0, 10);
                head.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100)); head.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                head.Controls.Add(WorkspaceLabel(title, true), 0, 0);
                var closeBtn = WindowButton("Close", "\uE8BB"); closeBtn.Size = Dpi.Sz(28, 28); closeBtn.Dock = DockStyle.None; closeBtn.DialogResult = DialogResult.Cancel;
                head.Controls.Add(closeBtn, 1, 0); Append(layout, head);
                var tb = new TextBox { Text = initial ?? "" };
                EntryInput(layout, label, tb, false);
                var btns = new BufferedFlowPanel { AutoSize = true, Dock = DockStyle.Top, WrapContents = false, Margin = Dpi.Pad(0, 2, 0, 0) };
                var ok = ButtonFor("OK"); ok.Tag = "primary"; ok.DialogResult = DialogResult.OK;
                var cancel = ButtonFor("Cancel"); cancel.DialogResult = DialogResult.Cancel;
                d.AcceptButton = ok; d.CancelButton = cancel;
                btns.Controls.Add(ok); btns.Controls.Add(cancel);
                Append(layout, btns);
                d.Controls.Add(layout);
                PaintControls(d, palette.Canvas);
                ShowWorkspaceDialog(d);
                return d.DialogResult == DialogResult.OK ? tb.Text : null;
            }
        }

        // --- Full-Size Image & GIF Lightbox with Zoom & Pan ---
        sealed class ZoomableImageCanvas : Control
        {
            Image image;
            bool animated;
            double zoom = 1.0;
            float panX, panY;
            bool dragging;
            Point dragStart;
            float dragOriginX, dragOriginY;
            public event Action<double> ZoomChanged;

            public ZoomableImageCanvas()
            {
                SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
                Cursor = Cursors.Hand;
            }

            public double Zoom { get { return zoom; } }

            public void SetImage(Image next)
            {
                StopAnimation();
                image = next;
                zoom = 1.0;
                panX = panY = 0;
                if (image != null && ImageAnimator.CanAnimate(image)) {
                    animated = true;
                    ImageAnimator.Animate(image, OnFrameChanged);
                }
                NotifyZoom();
                Invalidate();
            }

            public void SetZoom(double next)
            {
                double clamped = Math.Max(0.5, Math.Min(5.0, Math.Round(next * 20.0) / 20.0));
                zoom = clamped;
                if (zoom <= 1.01) { panX = 0; panY = 0; }
                Cursor = zoom > 1.01 ? Cursors.SizeAll : Cursors.Hand;
                NotifyZoom();
                Invalidate();
            }

            void NotifyZoom() { if (ZoomChanged != null) ZoomChanged(zoom); }

            void OnFrameChanged(object sender, EventArgs e)
            {
                if (IsDisposed || !IsHandleCreated) return;
                try { BeginInvoke(new Action(Invalidate)); } catch {}
            }

            void StopAnimation()
            {
                if (animated && image != null) {
                    try { ImageAnimator.StopAnimate(image, OnFrameChanged); } catch {}
                }
                animated = false;
            }

            protected override void Dispose(bool disposing)
            {
                if (disposing) StopAnimation();
                base.Dispose(disposing);
            }

            protected override void OnMouseWheel(MouseEventArgs e)
            {
                base.OnMouseWheel(e);
                if (image == null) return;
                double factor = e.Delta > 0 ? 1.15 : (1.0 / 1.15);
                SetZoom(zoom * factor);
            }

            protected override void OnDoubleClick(EventArgs e)
            {
                base.OnDoubleClick(e);
                if (image == null) return;
                SetZoom(zoom > 1.05 ? 1.0 : 2.0);
            }

            protected override void OnMouseDown(MouseEventArgs e)
            {
                base.OnMouseDown(e);
                Focus();
                if (e.Button == MouseButtons.Left && zoom > 1.01) {
                    dragging = true;
                    dragStart = e.Location;
                    dragOriginX = panX;
                    dragOriginY = panY;
                }
            }

            protected override void OnMouseMove(MouseEventArgs e)
            {
                base.OnMouseMove(e);
                if (!dragging) return;
                panX = dragOriginX + (e.X - dragStart.X);
                panY = dragOriginY + (e.Y - dragStart.Y);
                Invalidate();
            }

            protected override void OnMouseUp(MouseEventArgs e)
            {
                base.OnMouseUp(e);
                dragging = false;
            }

            protected override void OnPaint(PaintEventArgs e)
            {
                e.Graphics.Clear(BackColor);
                if (image == null || Width < 8 || Height < 8) return;
                if (animated) ImageAnimator.UpdateFrames(image);
                int pad = Dpi.S(16);
                float availW = Math.Max(1, Width - pad * 2);
                float availH = Math.Max(1, Height - pad * 2);
                float fit = Math.Min(availW / Math.Max(1, image.Width), availH / Math.Max(1, image.Height));
                if (fit > 1.0f && image.Width < availW && image.Height < availH) {
                    fit = Math.Min(fit, 1.5f);
                }
                float drawW = (float)(image.Width * fit * zoom);
                float drawH = (float)(image.Height * fit * zoom);
                float drawX = (Width - drawW) / 2f + panX;
                float drawY = (Height - drawH) / 2f + panY;
                e.Graphics.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
                e.Graphics.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.HighQuality;
                e.Graphics.PixelOffsetMode = System.Drawing.Drawing2D.PixelOffsetMode.HighQuality;
                e.Graphics.DrawImage(image, new RectangleF(drawX, drawY, drawW, drawH));
            }
        }

        static Image DecodeLightboxImage(byte[] bytes, string contentType)
        {
            if (bytes == null || bytes.Length == 0) return null;
            bool isWebp = String.Equals(contentType, "image/webp", StringComparison.OrdinalIgnoreCase) ||
                (bytes.Length >= 12 && bytes[0] == 'R' && bytes[1] == 'I' && bytes[2] == 'F' && bytes[3] == 'F' &&
                 bytes[8] == 'W' && bytes[9] == 'E' && bytes[10] == 'B' && bytes[11] == 'P');
            if (!isWebp) {
                try {
                    // Keep the MemoryStream alive by cloning non-GIF images, or attach stream for animated GIFs.
                    var ms = new MemoryStream(bytes, false);
                    var img = Image.FromStream(ms, false, true);
                    if (ImageAnimator.CanAnimate(img)) return img; // caller disposes img
                    using (ms) using (img) return new Bitmap(img);
                } catch {}
            }
            // Fallback via WIC (supports WebP, AVIF, etc.)
            using (var input = new MemoryStream(bytes, false)) {
                var frame = new System.Windows.Media.Imaging.BitmapImage();
                frame.BeginInit();
                frame.CacheOption = System.Windows.Media.Imaging.BitmapCacheOption.OnLoad;
                frame.CreateOptions = System.Windows.Media.Imaging.BitmapCreateOptions.IgnoreColorProfile;
                frame.StreamSource = input;
                frame.EndInit();
                var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(frame));
                using (var png = new MemoryStream()) {
                    encoder.Save(png);
                    png.Position = 0;
                    using (var decoded = Image.FromStream(png)) return new Bitmap(decoded);
                }
            }
        }

        async Task OpenAttachmentLightbox(string owner, long channelId, Attachment file)
        {
            if (busy || membership != owner || selected == null || selected.channel_id != channelId || file == null) return;
            status.Text = "Opening " + file.filename + "…";
            string tempPath = Path.Combine(profiles, ".lightbox-" + Guid.NewGuid().ToString("N"));
            try {
                byte[] bytes;
                using (var fs = new FileStream(tempPath, FileMode.CreateNew, FileAccess.ReadWrite, FileShare.None, 65536, FileOptions.DeleteOnClose)) {
                    await client.FetchPreview(owner, channelId, file, fs, CancellationToken.None);
                    fs.Position = 0;
                    using (var ms = new MemoryStream()) {
                        await fs.CopyToAsync(ms);
                        bytes = ms.ToArray();
                    }
                }
                if (IsDisposed || membership != owner) return;
                status.Text = "";
                ShowImageLightbox(file.filename, bytes, file.content_type, owner, channelId, file, null);
            } catch (Exception ex) {
                if (!IsDisposed) status.Text = ex.Message;
            }
        }

        async Task OpenUrlLightbox(string url)
        {
            if (String.IsNullOrEmpty(url) || IsDisposed) return;
            status.Text = "Loading image…";
            try {
                byte[] bytes = await Task.Run(() => {
                    ServicePointManager.SecurityProtocol |= SecurityProtocolType.Tls12;
                    var req = (HttpWebRequest)WebRequest.Create(url);
                    req.UserAgent = "Noise-Desktop/" + Application.ProductVersion;
                    req.Timeout = 10000;
                    req.ReadWriteTimeout = 10000;
                    using (var resp = (HttpWebResponse)req.GetResponse())
                    using (var stream = resp.GetResponseStream())
                    using (var ms = new MemoryStream()) {
                        var buf = new byte[16384];
                        int read, total = 0;
                        while ((read = stream.Read(buf, 0, buf.Length)) > 0) {
                            total += read;
                            if (total > 20 * 1024 * 1024) throw new IOException("Image exceeds 20 MiB preview limit.");
                            ms.Write(buf, 0, read);
                        }
                        return ms.ToArray();
                    }
                });
                if (IsDisposed) return;
                status.Text = "";
                string title = url.Split('/').LastOrDefault() ?? "Image";
                int q = title.IndexOf('?');
                if (q >= 0) title = title.Substring(0, q);
                ShowImageLightbox(title, bytes, "", null, 0, null, url);
            } catch {
                if (!IsDisposed) {
                    status.Text = "";
                    try { Process.Start(new ProcessStartInfo(url) { UseShellExecute = true }); } catch {}
                }
            }
        }

        void ShowImageLightbox(string title, byte[] bytes, string contentType, string owner, long channelId, Attachment attachment, string externalUrl)
        {
            Image decoded;
            try { decoded = DecodeLightboxImage(bytes, contentType); }
            catch { status.Text = "Could not decode image."; return; }
            if (decoded == null) { status.Text = "Could not decode image."; return; }

            int w = Math.Max(Dpi.S(540), Math.Min(Dpi.S(1120), (int)(ClientSize.Width * 0.90)));
            int h = Math.Max(Dpi.S(400), Math.Min(Dpi.S(780), (int)(ClientSize.Height * 0.88)));

            using (decoded)
            using (var dialog = new Form {
                Text = title ?? "Image viewer", Font = Font, AutoScaleMode = AutoScaleMode.None,
                FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false, StartPosition = FormStartPosition.CenterParent,
                ClientSize = new Size(w, h), KeyPreview = true
            }) {
                var layout = Grid(1, 2);
                layout.Margin = Padding.Empty;
                layout.RowStyles.Add(new RowStyle(SizeType.Absolute, Dpi.S(44)));
                layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));

                var top = Grid(2, 1);
                top.Tag = "bar"; top.Margin = Padding.Empty; top.Padding = Dpi.Pad(14, 6, 8, 6);
                top.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
                top.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));

                var heading = new Label {
                    Text = title ?? "Image", AutoSize = false, Dock = DockStyle.Fill, AutoEllipsis = true,
                    TextAlign = ContentAlignment.MiddleLeft, Font = fontCompactBold, UseMnemonic = false
                };
                var controls = new BufferedFlowPanel { AutoSize = true, WrapContents = false, Anchor = AnchorStyles.Right, Margin = Padding.Empty, Tag = "bar" };
                var zoomOut = new ChromeButton("−") { AccessibleName = "Zoom out" }; zoomOut.FitWidth(fontSmallBold);
                var zoomReset = new ChromeButton("100%") { AccessibleName = "Reset zoom" }; zoomReset.FitWidth(fontSmall); zoomReset.Width = Dpi.S(54);
                var zoomIn = new ChromeButton("+") { AccessibleName = "Zoom in" }; zoomIn.FitWidth(fontSmallBold);
                var saveOrOpen = new ChromeButton(attachment != null ? "Save as…" : "Open in browser"); saveOrOpen.FitWidth(fontSmall);
                var closeBtn = WindowButton("Close viewer", "\uE8BB"); closeBtn.Size = Dpi.Sz(28, 28); closeBtn.Dock = DockStyle.None;
                closeBtn.Click += (s, e) => dialog.Close();

                controls.Controls.Add(zoomOut);
                controls.Controls.Add(zoomReset);
                controls.Controls.Add(zoomIn);
                if (attachment != null || !String.IsNullOrEmpty(externalUrl)) controls.Controls.Add(saveOrOpen);
                controls.Controls.Add(closeBtn);
                top.Controls.Add(heading, 0, 0);
                top.Controls.Add(controls, 1, 0);

                var canvas = new ZoomableImageCanvas { Dock = DockStyle.Fill, BackColor = palette.IsDark ? Color.FromArgb(11, 13, 17) : palette.Bar };
                canvas.ZoomChanged += z => { zoomReset.Text = ((int)Math.Round(z * 100)) + "%"; zoomReset.Invalidate(); };
                canvas.SetImage(decoded);

                zoomIn.Click += (s, e) => canvas.SetZoom(canvas.Zoom * 1.25);
                zoomOut.Click += (s, e) => canvas.SetZoom(canvas.Zoom / 1.25);
                zoomReset.Click += (s, e) => canvas.SetZoom(1.0);
                saveOrOpen.Click += async (s, e) => {
                    if (attachment != null) {
                        dialog.Close();
                        await SaveAttachment(owner, channelId, attachment);
                    } else if (!String.IsNullOrEmpty(externalUrl)) {
                        try { Process.Start(new ProcessStartInfo(externalUrl) { UseShellExecute = true }); } catch {}
                    }
                };
                dialog.KeyDown += (s, e) => {
                    if (e.KeyCode == Keys.Escape) { e.Handled = true; dialog.Close(); }
                    else if (e.KeyCode == Keys.Add || e.KeyCode == Keys.Oemplus) { e.Handled = true; canvas.SetZoom(canvas.Zoom * 1.25); }
                    else if (e.KeyCode == Keys.Subtract || e.KeyCode == Keys.OemMinus) { e.Handled = true; canvas.SetZoom(canvas.Zoom / 1.25); }
                    else if (e.KeyCode == Keys.D0 || e.KeyCode == Keys.NumPad0) { e.Handled = true; canvas.SetZoom(1.0); }
                };

                layout.Controls.Add(top, 0, 0);
                layout.Controls.Add(canvas, 0, 1);
                dialog.Controls.Add(layout);
                dialog.CancelButton = closeBtn;
                PaintControls(dialog, palette.Canvas);
                canvas.BackColor = palette.IsDark ? Color.FromArgb(11, 13, 17) : palette.Bar;
                ShowWorkspaceDialog(dialog);
            }
        }

        // --- Background GitHub Releases Update Checker ---
        async void CheckForDesktopUpdateAsync()
        {
            try {
                await Task.Delay(5000).ConfigureAwait(false);
                ServicePointManager.SecurityProtocol |= SecurityProtocolType.Tls12;
                var req = (HttpWebRequest)WebRequest.Create("https://api.github.com/repos/jmpijll/noise/releases/latest");
                req.UserAgent = "Noise-Desktop/" + Application.ProductVersion;
                req.Timeout = 6000;
                req.ReadWriteTimeout = 6000;
                using (var resp = (HttpWebResponse)await req.GetResponseAsync().ConfigureAwait(false))
                using (var sr = new StreamReader(resp.GetResponseStream(), Encoding.UTF8)) {
                    string json = await sr.ReadToEndAsync().ConfigureAwait(false);
                    var data = new JavaScriptSerializer().Deserialize<Dictionary<string, object>>(json);
                    object tagObj, urlObj;
                    if (data != null && data.TryGetValue("tag_name", out tagObj) && data.TryGetValue("html_url", out urlObj)) {
                        string tag = Convert.ToString(tagObj).TrimStart('v', 'V');
                        string htmlUrl = Convert.ToString(urlObj);
                        Version latest, current;
                        if (Version.TryParse(tag, out latest) && Version.TryParse(Application.ProductVersion, out current) && latest > current &&
                            htmlUrl.StartsWith("https://github.com/", StringComparison.OrdinalIgnoreCase)) {
                            if (!IsDisposed && IsHandleCreated) {
                                BeginInvoke(new Action(() => ShowUpdateBadge(tag, htmlUrl)));
                            }
                        }
                    }
                }
            } catch {}
        }

        void ShowUpdateBadge(string tag, string url)
        {
            if (updateBadge == null || IsDisposed) return;
            updateBadge.Text = "Update v" + tag + " ↗";
            updateBadge.Tag = url;
            updateBadge.Visible = true;
        }
    }
}

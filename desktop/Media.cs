using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Windows.Forms;
using System.Web.Script.Serialization;

namespace Noise.Desktop
{
    internal sealed class AudioDevice
    {
        public string id, name, direction;
        public override string ToString() { return name; }
    }

    // stdin belongs to the client. Closing it ends capture even if the form's
    // process dies. Workers report fixed status words without logging credentials.
    internal sealed class MediaWorker : IDisposable
    {
        Process child;
        public MediaWorker(string helper, string[] arguments, Control ui, Action<MediaWorker,string> changed)
        {
            var start = new ProcessStartInfo(helper, String.Join(" ", arguments.Select(NativeClient.Quote))) {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true,
                RedirectStandardOutput = true, RedirectStandardError = true };
            child = new Process { StartInfo = start, EnableRaisingEvents = true };
            Action<string> post = state => {
                if (!ui.IsHandleCreated || ui.IsDisposed) return;
                try { ui.BeginInvoke(new Action(() => { if (child != null) changed(this, state); })); }
                catch (InvalidOperationException) {}
            };
            child.OutputDataReceived += (s,e) => {
                int peak;
                if (e.Data == "ready" || e.Data == "audio-unavailable"
                    || (e.Data!=null && e.Data.StartsWith("peak ") && Int32.TryParse(e.Data.Substring(5),out peak) && peak>=0 && peak<=100))
                    post(e.Data);
            };
            child.Exited += (s,e) => {
                try { post(((Process)s).ExitCode == 0 ? "ended" : "failed"); } catch (InvalidOperationException) {}
            };
            try { child.Start(); child.BeginOutputReadLine(); child.BeginErrorReadLine(); }
            catch { Dispose(); throw; }
        }
        public void Command(string line)
        {
            var p = child;
            if (p == null) return;
            try { p.StandardInput.WriteLine(line); p.StandardInput.Flush(); }
            catch (IOException) {} catch (InvalidOperationException) {}
        }
        public void Dispose()
        {
            var p = child; child = null;
            if (p == null) return;
            try {
                p.StandardInput.Close();
                if (!p.WaitForExit(700)) { p.Kill(); p.WaitForExit(700); }
            }
            catch (IOException) {} catch (InvalidOperationException) {}
            finally { p.Dispose(); }
        }
    }

    internal sealed partial class ChatForm
    {
        readonly Button voiceButton = ButtonFor("Join voice"), muteButton = ButtonFor("Mute"), shareButton = ButtonFor("Share screen");
        readonly Label mediaStatus = LabelFor("");
        readonly ComboBox gameFocus = Choice("Game audio");
        readonly TableLayoutPanel micSettings = Stack();
        readonly CheckBox liveEcho = new CheckBox { Text="Echo cancellation", AutoSize=true };
        readonly CheckBox livePush = new CheckBox { Text="Push to talk", AutoSize=true };
        readonly NumericUpDown gain = new NumericUpDown { Minimum=0, Maximum=200, Value=100, Increment=5,
            Width=55, AccessibleName="Microphone gain (percent)" };
        MediaWorker microphone, output, screenShare;
        Process audioSource;
        bool voiceConnected, muted, pushToTalk, talking, changingGame, configuringMic;
        long ownMemberId;
        byte? ownMic, ownVideo, ownGame;
        string outputDevice = "default", inputDevice, outputSelection;
        Track[] liveMedia = new Track[0], watchedSources = new Track[0];
        readonly Random tracksRandom = new Random();
        sealed class GameChoice {
            public string Name;
            public Track Source;
            public override string ToString() { return Name; }
        }
        static ComboBox Choice(string label) {
            return new ComboBox { DropDownStyle = ComboBoxStyle.DropDownList, AccessibleName = label, Dock = DockStyle.Fill };
        }
        void BuildRoomMedia(TableLayoutPanel room)
        {
            RoomAction(voiceButton); voiceButton.Tag = "primary"; Append(room,voiceButton);
            RoomAction(muteButton); Append(room,muteButton);
            var micRow = Grid(2,1); micRow.AutoSize = true;
            micRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            micRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            micRow.Controls.Add(LabelFor("Microphone gain (%)"),0,0); micRow.Controls.Add(gain,1,0);
            Append(micSettings,liveEcho); Append(micSettings,livePush); Append(micSettings,micRow);
            Append(room,micSettings);
            RoomAction(shareButton); Append(room,shareButton);
            Append(room,gameFocus); mediaStatus.Tag = "muted";
            mediaStatus.TextChanged += (s,e) => mediaStatus.Visible = mediaStatus.Text.Length > 0;
            mediaStatus.Visible = false; Append(room,mediaStatus);
            voiceButton.Click += async (s,e) => {
                if (voiceConnected) { LeaveVoice(); mediaStatus.Text = "Left voice."; }
                else await Act(async () => { await LoadRoom(); await VoiceOptions(); });
            };
            muteButton.Click += (s,e) => {
                if (!pushToTalk && microphone != null) { muted = !muted; TransmitVoice(); RefreshMediaButtons(); }
            };
            muteButton.MouseDown += (s,e) => { if (pushToTalk && e.Button == MouseButtons.Left) { talking = true; TransmitVoice(); } };
            muteButton.MouseUp += (s,e) => ReleaseTalk();
            muteButton.MouseCaptureChanged += (s,e) => { if (!muteButton.Capture) ReleaseTalk(); };
            muteButton.KeyDown += (s,e) => { if (pushToTalk && e.KeyCode == Keys.Space) { talking = true; TransmitVoice(); e.SuppressKeyPress = true; } };
            muteButton.KeyUp += (s,e) => { if (e.KeyCode == Keys.Space) ReleaseTalk(); };
            muteButton.LostFocus += (s,e) => ReleaseTalk();
            Deactivate += (s,e) => ReleaseTalk();
            shareButton.Click += async (s,e) => {
                if (screenShare != null) { StopShare(); mediaStatus.Text = "Sharing stopped."; }
                else await Act(async () => { await LoadRoom(); ShareOptions(); });
            };
            gameFocus.SelectedIndexChanged += (s,e) => { if (!changingGame) RefreshOutput(); };
            gain.ValueChanged += (s,e) => { if (microphone!=null) microphone.Command("gain "+(int)gain.Value); };
            livePush.CheckedChanged += (s,e) => {
                if (configuringMic || microphone==null) return;
                pushToTalk=livePush.Checked; muted=!pushToTalk; talking=false; TransmitVoice(); RefreshMediaButtons();
            };
            liveEcho.CheckedChanged += (s,e) => {
                if (configuringMic || microphone==null) return;
                try { StartMicrophone(); } catch { LeaveVoice(); mediaStatus.Text="Could not reopen the microphone."; }
            };
            RefreshMediaButtons();
        }
        void ReleaseTalk() { if (talking) { talking = false; TransmitVoice(); } }
        void TransmitVoice() { if (microphone != null) microphone.Command(!muted && (!pushToTalk || talking) ? "unmute" : "mute"); }
        void RefreshMediaButtons()
        {
            bool room = membership != null && voiceRooms.SelectedItem != null;
            voiceButton.Text = voiceConnected ? "Leave voice" : "Join voice";
            voiceButton.Enabled = room && (!busy || voiceConnected);
            shareButton.Text = screenShare == null ? "Share screen" : "Stop sharing";
            shareButton.Enabled = room && (!busy || screenShare != null);
            muteButton.Visible = microphone != null;
            micSettings.Visible = microphone != null;
            muteButton.Text = pushToTalk ? "Hold to talk" : (muted ? "Unmute" : "Mute");
            gameFocus.Visible = gameFocus.Items.Count > 1;
        }
        byte FreeTrack()
        {
            var taken = new HashSet<byte>(liveMedia.Select(t => t.track));
            foreach (var t in new byte?[] {ownMic,ownVideo,ownGame}) if (t.HasValue) taken.Add(t.Value);
            int first = tracksRandom.Next(255);
            for (int i=0; i<255; i++) {
                byte candidate = (byte)(1 + (first+i)%255);
                if (!taken.Contains(candidate)) return candidate;
            }
            throw new IOException("This room has no free media tracks.");
        }
        void MediaPresence(Track[] tracks) { liveMedia = tracks ?? new Track[0]; RefreshGameChoices(); }
        void ClearGameChoice() { watchedSources = new Track[0]; RefreshGameChoices(); }
        void RefreshGameChoices()
        {
            var prior = gameFocus.SelectedItem as GameChoice;
            changingGame = true;
            try {
                gameFocus.Items.Clear(); gameFocus.Items.Add(new GameChoice { Name="Game audio off" });
                gameFocus.SelectedIndex = 0;
                foreach (var opened in watchedSources) {
                    var source = liveMedia.FirstOrDefault(opened.Matches);
                    if (source == null || !source.game_audio_track.HasValue) continue;
                    string name;
                    if (!members.TryGetValue(source.member_id,out name)) name = "Member " + source.member_id;
                    var item = new GameChoice { Name="Hear " + name + " / " + source.track, Source=source };
                    gameFocus.Items.Add(item);
                    if (prior != null && prior.Source != null && source.Matches(prior.Source)) gameFocus.SelectedItem = item;
                }
            }
            finally { changingGame = false; }
            RefreshOutput(); RefreshMediaButtons();
        }
        static object Publication(Track t) { return new { track=t.track, generation=t.generation }; }
        void RefreshOutput()
        {
            var room = voiceRooms.SelectedItem as Channel;
            var focus = gameFocus.SelectedItem as GameChoice;
            if (membership == null || room == null || (!voiceConnected && (focus == null || focus.Source == null))) { StopOutput(); return; }
            var watches = new List<object>();
            int microphoneLimit = focus == null || focus.Source == null ? 16 : 15;
            if (voiceConnected) foreach (var mic in liveMedia.Where(t => t.audio_kind == "microphone" && t.member_id != ownMemberId).OrderBy(t => t.track).Take(microphoneLimit))
                watches.Add(new { microphone = new { audio=Publication(mic) } });
            if (focus != null && focus.Source != null) {
                var src = focus.Source;
                var game = liveMedia.FirstOrDefault(t => t.track == src.game_audio_track && t.member_id == src.member_id && t.audio_kind == "game");
                if (game != null) watches.Add(new { game = new { audio=Publication(game), video=Publication(src) } });
            }
            string selection = new JavaScriptSerializer().Serialize(watches);
            if (selection == outputSelection) return;
            StopOutput(); outputSelection = selection;
            output = new MediaWorker(playerPath,new[] {"audio","mix",membership,room.channel_id.ToString(),selection,"86400",outputDevice},this,MediaEvent);
        }
        void StopOutput() { if (output != null) output.Dispose(); output = null; outputSelection = null; }
        void LeaveVoice()
        {
            if (microphone != null) microphone.Dispose();
            microphone = null; voiceConnected = false; ownMic = null; talking = false;
            StopOutput(); RefreshOutput(); RefreshMediaButtons();
        }
        void StopShare()
        {
            if (screenShare != null) screenShare.Dispose();
            screenShare = null; ownVideo = ownGame = null;
            if (audioSource != null) audioSource.Dispose();
            audioSource = null; RefreshMediaButtons();
        }
        void EndRoomMedia()
        {
            watchedSources = liveMedia = new Track[0]; changingGame = true;
            try { gameFocus.Items.Clear(); } finally { changingGame = false; }
            LeaveVoice(); StopShare(); mediaStatus.Text = "";
        }
        void MediaEvent(MediaWorker worker, string value)
        {
            bool failed = value == "failed";
            if (worker == microphone) {
                if (value == "ready") { microphone.Command("gain "+(int)gain.Value); TransmitVoice(); mediaStatus.Text = "In voice."; }
                else { LeaveVoice(); mediaStatus.Text = failed ? "Microphone unavailable. Check the device or rejoin." : "Voice ended."; }
            } else if (worker == screenShare) {
                if (value == "ready") mediaStatus.Text = "Sharing with this room.";
                else if (value == "audio-unavailable") mediaStatus.Text = "Sharing video. Selected app audio is unavailable.";
                else { StopShare(); mediaStatus.Text = failed ? "Share unavailable. Check Windows capture and AV1 encoder support." : "Sharing ended."; }
            } else if (worker == output && value != "ready") {
                output.Dispose(); output = null;
                mediaStatus.Text = failed ? "Playback unavailable. Check the output device or rejoin." : "Playback ended.";
            }
            RefreshMediaButtons();
        }
        static Form OptionsForm(string title, Font font, TableLayoutPanel fields) {
            var d = new Form { Text=title, Font=font, StartPosition=FormStartPosition.CenterParent,
                FormBorderStyle=FormBorderStyle.FixedDialog, MaximizeBox=false, MinimizeBox=false, ShowInTaskbar=false,
                AutoSize=true, AutoSizeMode=AutoSizeMode.GrowAndShrink, Padding=new Padding(12) };
            fields.AutoSize=true; fields.AutoSizeMode=AutoSizeMode.GrowAndShrink; fields.Dock=DockStyle.None;
            fields.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize)); fields.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,300));
            d.Controls.Add(fields); return d;
        }
        static void Option(TableLayoutPanel fields,int row,string name, Control value) {
            fields.RowStyles.Add(new RowStyle(SizeType.AutoSize)); fields.Controls.Add(LabelFor(name),0,row); fields.Controls.Add(value,1,row);
        }
        static void Confirm(Form d, TableLayoutPanel fields, int row, string action) {
            var buttons=new FlowLayoutPanel { AutoSize=true }; var go=ButtonFor(action); var cancel=ButtonFor("Cancel");
            go.DialogResult=DialogResult.OK; cancel.DialogResult=DialogResult.Cancel;
            d.AcceptButton=go; d.CancelButton=cancel; buttons.Controls.Add(go); buttons.Controls.Add(cancel);
            fields.Controls.Add(buttons,1,row);
        }
        async System.Threading.Tasks.Task VoiceOptions() {
            var devices=await client.AudioDevices();
            var fields=Grid(2,7);
            using (var d=OptionsForm("Join voice",Font,fields)) {
                var input=Choice("Microphone"); var playback=Choice("Output");
                input.Items.Add("Listen only"); input.Items.Add("Default communications microphone");
                playback.Items.Add("Default communications speakers");
                foreach (var device in devices) (device.direction == "Microphone" ? input : playback).Items.Add(device);
                input.SelectedIndex=devices.Any(v=>v.direction=="Microphone") ? 1 : 0; playback.SelectedIndex=0;
                var arrangement = Choice("Listening setup"); arrangement.Items.AddRange(new[] {"Headset","Speakers (enables echo cancellation)"}); arrangement.SelectedIndex=0;
                var push = new CheckBox { Text="Push to talk", AutoSize=true };
                var echo = new CheckBox { Text="Echo cancellation", AutoSize=true };
                var test=ButtonFor("Test microphone"); var meter=new ProgressBar { AccessibleName="Local mic level", Width=100 };
                var previewBox=new FlowLayoutPanel { AutoSize=true }; previewBox.Controls.Add(test); previewBox.Controls.Add(meter);
                MediaWorker preview=null;
                Action stopPreview=()=>{ if (preview!=null) preview.Dispose(); preview=null; meter.Value=0; test.Text="Test microphone"; };
                Action update=()=>{ stopPreview(); push.Enabled=echo.Enabled=test.Enabled=arrangement.Enabled=input.SelectedIndex>0; };
                input.SelectedIndexChanged += (s,e) => update(); playback.SelectedIndexChanged += (s,e) => stopPreview();
                arrangement.SelectedIndexChanged += (s,e) => { echo.Checked=arrangement.SelectedIndex==1; };
                echo.CheckedChanged += (s,e) => stopPreview();
                Func<ComboBox,string> endpointId=c=>c.SelectedItem is AudioDevice ? ((AudioDevice)c.SelectedItem).id : "default";
                test.Click += (s,e) => {
                    if (preview!=null) { stopPreview(); return; }
                    try {
                        preview=new MediaWorker(playerPath,new[] {"audio","check-mic",endpointId(input),endpointId(playback),echo.Checked ? "aec" : "raw"},this,
                            (w,v)=>{
                                if (d.IsDisposed || preview!=w) return;
                                if (v.StartsWith("peak ")) meter.Value=Int32.Parse(v.Substring(5));
                                else if (v=="ended" || v=="failed") { stopPreview(); if (v=="failed") test.Text="Mic unavailable · retry"; }
                            });
                        test.Text="Stop mic test";
                    } catch { stopPreview(); test.Text="Mic unavailable · retry"; }
                };
                Option(fields,0,"Microphone",input); Option(fields,1,"Output",playback); Option(fields,2,"Listening setup",arrangement);
                fields.Controls.Add(push,1,3); fields.Controls.Add(echo,1,4); fields.Controls.Add(previewBox,1,5);
                Confirm(d,fields,6,"Join"); PaintControls(d,palette.Canvas); update();
                DialogResult answer;
                try { answer=d.ShowDialog(this); } finally { stopPreview(); }
                if (answer != DialogResult.OK) return;
                StartVoice(input.SelectedIndex == 0 ? null : endpointId(input), endpointId(playback), push.Checked, echo.Checked);
            }
        }
        void StartVoice(string input, string playback, bool push, bool echo)
        {
            var room=voiceRooms.SelectedItem as Channel;
            if (room == null || membership == null) return;
            outputDevice=playback; inputDevice=input; voiceConnected=true; muted=false; pushToTalk=push; talking=false;
            configuringMic=true;
            try { liveEcho.Checked=echo; livePush.Checked=push; gain.Value=100; }
            finally { configuringMic=false; }
            try {
                StopOutput(); RefreshOutput();
                if (input != null) {
                    StartMicrophone();
                } else mediaStatus.Text="Listening to this room.";
            } catch { LeaveVoice(); throw; }
            RefreshMediaButtons();
        }
        void StartMicrophone()
        {
            if (microphone!=null) { microphone.Dispose(); microphone=null; }
            ownMic=FreeTrack(); talking=false;
            var room=(Channel)voiceRooms.SelectedItem;
            var args=new List<string> { "audio","mic",membership,room.channel_id.ToString(),ownMic.ToString(),"86400",inputDevice };
            if (liveEcho.Checked) args.AddRange(new[] { "--aec",outputDevice });
            args.Add("--controlled");
            microphone=new MediaWorker(playerPath,args.ToArray(),this,MediaEvent);
            mediaStatus.Text="Connecting microphone…";
        }
        sealed class ProcessChoice {
            public int Pid; public long Started; public string Title;
            public override string ToString() { return Title; }
        }
        void ShareOptions() {
            var fields=Grid(2,6);
            using (var d=OptionsForm("Share screen",Font,fields)) {
                var color=Choice("Source colour"); color.Items.AddRange(new[] {"SDR","HDR"}); color.SelectedIndex=0;
                var fps=Choice("Frame rate"); fps.Items.AddRange(new[] {"30","60","120"}); fps.SelectedIndex=1;
                var rate=new NumericUpDown { Minimum=1, Maximum=1000, Value=20 };
                var mode=Choice("Bitrate mode"); mode.Items.AddRange(new[] {"Auto","Manual"}); mode.SelectedIndex=0;
                var audio=Choice("App to share audio from"); audio.Items.Add("No app audio"); audio.SelectedIndex=0;
                int self;
                using(var current = Process.GetCurrentProcess()) self = current.Id;
                foreach(var p in Process.GetProcesses()) using(p) { try {
                    if (p.Id != self && p.MainWindowHandle != IntPtr.Zero && p.MainWindowTitle.Length != 0)
                        audio.Items.Add(new ProcessChoice { Pid=p.Id, Started=p.StartTime.ToUniversalTime().Ticks,
                            Title=p.ProcessName+" — "+p.MainWindowTitle });
                } catch (InvalidOperationException) {} catch (System.ComponentModel.Win32Exception) {} }
                Option(fields,0,"Colour",color); Option(fields,1,"Frames per second",fps); Option(fields,2,"Target Mbps",rate);
                Option(fields,3,"Bitrate mode",mode); Option(fields,4,"Share audio from",audio);
                Confirm(d,fields,5,"Choose window or screen…"); PaintControls(d,palette.Canvas);
                if (d.ShowDialog(this) != DialogResult.OK) return;
                StartShare(color.Text.ToLowerInvariant(),fps.Text,((int)rate.Value*1000).ToString(),mode.Text.ToLowerInvariant(),audio.SelectedItem as ProcessChoice);
            }
        }
        void StartShare(string color,string fps,string rate,string mode,ProcessChoice game) {
            var room=voiceRooms.SelectedItem as Channel;
            if (membership == null || room == null) return;
            try {
                ownVideo=FreeTrack();
                var args=new List<string> { "share-picker",membership,room.channel_id.ToString(),ownVideo.ToString(),color,fps,rate,mode };
                if (game != null) {
                    audioSource=Process.GetProcessById(game.Pid);
                    if (audioSource.Handle == IntPtr.Zero || audioSource.HasExited || audioSource.StartTime.ToUniversalTime().Ticks != game.Started)
                        throw new IOException("The selected audio application has ended.");
                    ownGame=FreeTrack(); args.Add(ownGame.ToString()); args.Add(game.Pid.ToString());
                }
                screenShare=new MediaWorker(playerPath,args.ToArray(),this,MediaEvent);
                mediaStatus.Text="Choose an item in the Windows picker.";
            } catch { StopShare(); throw; }
            RefreshMediaButtons();
        }
    }
}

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
        readonly string tag;
        public MediaWorker(string helper, string[] arguments, Control ui, Action<MediaWorker,string> changed)
        {
            tag = String.Join(" ", arguments.Take(2));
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
                if (e.Data == "ready" || e.Data == "audio-unavailable" || e.Data == "aec-unavailable"
                    || (e.Data!=null && e.Data.StartsWith("speaking "))
                    || (e.Data!=null && e.Data.StartsWith("peak ") && Int32.TryParse(e.Data.Substring(5),out peak) && peak>=0 && peak<=100)) {
                    if (e.Data == "ready" || e.Data == "audio-unavailable" || e.Data == "aec-unavailable")
                        DesktopLog.Write("media", tag + " -> " + e.Data);
                    post(e.Data);
                }
            };
            child.ErrorDataReceived += (s,e) => {
                if (!String.IsNullOrWhiteSpace(e.Data)) DesktopLog.Write("media-err", tag + ": " + e.Data);
            };
            child.Exited += (s,e) => {
                try {
                    int code = ((Process)s).ExitCode;
                    DesktopLog.Write("media", tag + " exited code=" + code);
                    post(code == 0 ? "ended" : "failed");
                } catch (InvalidOperationException) {}
            };
            try {
                DesktopLog.Write("media", "start " + tag);
                child.Start(); child.BeginOutputReadLine(); child.BeginErrorReadLine();
            }
            catch (Exception ex) { DesktopLog.Write("media-err", "start failed " + tag + ": " + ex.Message); Dispose(); throw; }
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
        readonly VoiceIconButton voiceButton = new VoiceIconButton("leave"), muteButton = new VoiceIconButton("mic"),
            shareButton = new VoiceIconButton("share"), deafenButton = new VoiceIconButton("headset"),
            soundboardButton = new VoiceIconButton("music"), audioOptionsButton = new VoiceIconButton("settings");
        readonly HashSet<long> speakingMembers = new HashSet<long>();
        ActiveSoundboard activeSoundboard;
        int micReconnectAttempts, outputReconnectAttempts;
        readonly Label mediaStatus = LabelFor("");
        readonly ComboBox gameFocus = Choice("Game audio");
        bool echoCancellation;
        int microphoneGain=100;
        MediaWorker microphone, output, screenShare;
        Process audioSource;
        bool voiceConnected, muted, deafened, pushToTalk, talking, changingGame, playbackReady, microphoneUsed;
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
            return new ThemedChoice { AccessibleName = label, Dock = DockStyle.Fill };
        }
        void BindRoomMedia()
        {
            voiceButton.Click += async (s,e) => await Act(async () => { ClearRoom(); await RefreshOnlineMembers(); });
            muteButton.Click += (s,e) => {
                if (!voiceConnected || deafened) return;
                if (microphone == null) {
                    try {
                        if (inputDevice==null) inputDevice="default";
                        muted=false; StartMicrophone();
                    } catch { status.Text="Could not open the microphone."; }
                } else if (!pushToTalk) {
                    muted=!muted;
                    PlayDesktopChime(muted ? "mute" : "unmute");
                    TransmitVoice();
                }
                RefreshMediaButtons();
            };
            deafenButton.Click += (s,e) => SetDeafened(!deafened);
            soundboardButton.Click += (s,e) => {
                try { ToggleSoundboardPopover(soundboardButton); }
                catch (Exception ex) { status.Text=ex.Message; }
            };
            audioOptionsButton.Click += (s,e) => {
                try { ToggleVoiceOptions(audioOptionsButton); }
                catch (Exception ex) { status.Text=ex.Message; }
            };
            muteButton.MouseDown += (s,e) => { if (!deafened && pushToTalk && e.Button == MouseButtons.Left) { talking = true; TransmitVoice(); } };
            muteButton.MouseUp += (s,e) => ReleaseTalk();
            muteButton.MouseCaptureChanged += (s,e) => { if (!muteButton.Capture) ReleaseTalk(); };
            muteButton.KeyDown += (s,e) => { if (!deafened && pushToTalk && e.KeyCode == Keys.Space) { talking = true; TransmitVoice(); e.SuppressKeyPress = true; } };
            muteButton.KeyUp += (s,e) => { if (e.KeyCode == Keys.Space) ReleaseTalk(); };
            muteButton.LostFocus += (s,e) => ReleaseTalk();
            Deactivate += (s,e) => ReleaseTalk();
            shareButton.Click += async (s,e) => {
                if (screenShare != null) { StopShare(); mediaStatus.Text = "Sharing stopped."; }
                else await Act(async () => { await LoadRoom(); if (voiceConnected) ShareOptions(); });
            };
            gameFocus.SelectedIndexChanged += (s,e) => { if (!changingGame) { RefreshOutput(); SyncStreamAudioControls(); } };
            RefreshMediaButtons();
        }
        void ReleaseTalk() { if (talking) { talking = false; TransmitVoice(); } }
        void TransmitVoice() {
            if (microphone != null) microphone.Command(localMicTests==0 && !deafened && !muted && (!pushToTalk || talking) ? "unmute" : "mute");
            RefreshVoiceDock();
        }
        void SetDeafened(bool next)
        {
            if (!voiceConnected || deafened==next) return;
            deafened=next; talking=false;
            PlayDesktopChime(next ? "deafen" : "undeafen");
            TransmitVoice();
            if(output!=null) output.Command(next?"deafen":"undeafen");
            RefreshMediaButtons();
        }
        void RefreshMediaButtons()
        {
            bool room=membership!=null && mediaRoom!=null;
            voiceButton.Enabled=voiceConnected && !busy;
            shareButton.Enabled=room && (!busy || screenShare!=null);
            muteButton.Enabled=voiceConnected && !deafened;
            deafenButton.Enabled=voiceConnected;
            soundboardButton.Enabled=voiceConnected;
            SyncStreamAudioControls();
            RefreshVoiceDock();
            onlineTree.Invalidate();
            channels.Invalidate();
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
        static bool SameTracks(Track[] a, Track[] b)
        {
            if (a == null || b == null || a.Length != b.Length) return false;
            for (int i = 0; i < a.Length; i++) {
                if (a[i].track != b[i].track || a[i].generation != b[i].generation || a[i].member_id != b[i].member_id ||
                    a[i].kind != b[i].kind || a[i].codec != b[i].codec || a[i].audio_kind != b[i].audio_kind ||
                    a[i].game_audio_track != b[i].game_audio_track || a[i].rendition_of != b[i].rendition_of)
                    return false;
            }
            return true;
        }
        void MediaPresence(Track[] tracks)
        {
            var next = tracks ?? new Track[0];
            bool changed = !SameTracks(liveMedia, next);
            liveMedia = next;
            RefreshGameChoices(changed);
        }
        void ClearGameChoice() { watchedSources = new Track[0]; RefreshGameChoices(true); }
        void RefreshGameChoices(bool forceUiRefresh = true)
        {
            var prior = gameFocus.SelectedItem as GameChoice;
            var next = new List<GameChoice> { new GameChoice { Name="Game audio off" } };
            foreach (var opened in watchedSources) {
                var source = liveMedia.FirstOrDefault(opened.Matches);
                if (source == null || !liveMedia.Any(t => t.track == source.game_audio_track && t.member_id == source.member_id &&
                    t.kind == "audio" && t.audio_kind == "game" && t.codec == "opus")) continue;
                string name;
                if (!members.TryGetValue(source.member_id,out name)) name = "Member " + source.member_id;
                next.Add(new GameChoice { Name="Hear " + name + " / " + source.track, Source=source });
            }
            bool unchanged = gameFocus.Items.Count == next.Count && next.Select((item, i) => {
                var old = gameFocus.Items[i] as GameChoice;
                if (old == null || old.Name != item.Name) return false;
                return old.Source == null ? item.Source == null : (item.Source != null && old.Source.Matches(item.Source));
            }).All(same => same);
            if (!unchanged) {
                changingGame = true;
                try {
                    gameFocus.Items.Clear();
                    foreach (var item in next) gameFocus.Items.Add(item);
                    var keep = prior == null || prior.Source == null ? next[0]
                        : next.FirstOrDefault(x => x.Source != null && x.Source.Matches(prior.Source)) ?? next[0];
                    gameFocus.SelectedItem = keep;
                }
                finally { changingGame = false; }
            }
            string prevOut = outputSelection;
            RefreshOutput();
            if (forceUiRefresh || !unchanged || outputSelection != prevOut) RefreshMediaButtons();
        }
        static object Publication(Track t) { return new { track=t.track, generation=t.generation }; }
        string UserVolumeKey(long memberId)
        {
            var server = DescribeServer(membership);
            return (server == null ? "local" : server.Pin) + ":" + memberId;
        }
        internal int GetUserVolume(long memberId)
        {
            if (voicePrefs.UserVolumes == null) return 100;
            int value;
            if (voicePrefs.UserVolumes.TryGetValue(UserVolumeKey(memberId), out value))
                return Math.Max(0, Math.Min(200, value));
            return 100;
        }
        internal void SetUserVolume(long memberId, int percent)
        {
            percent = Math.Max(0, Math.Min(200, percent));
            if (voicePrefs.UserVolumes == null) voicePrefs.UserVolumes = new Dictionary<string, int>();
            string key = UserVolumeKey(memberId);
            if (percent == 100) voicePrefs.UserVolumes.Remove(key);
            else voicePrefs.UserVolumes[key] = percent;
            if (output != null) {
                foreach (var mic in liveMedia.Where(t => t.audio_kind == "microphone" && t.member_id == memberId))
                    output.Command("track-volume " + mic.track + " " + percent);
            }
            QueueVoiceSave();
            tiles.Invalidate(true);
            onlineTree.Invalidate();
        }
        void RefreshOutput()
        {
            var room = mediaRoom;
            var focus = gameFocus.SelectedItem as GameChoice;
            if (membership == null || room == null || (!voiceConnected && (focus == null || focus.Source == null))) { StopOutput(); return; }
            var watches = new List<object>();
            var customTracks = new List<string>();
            int microphoneLimit = focus == null || focus.Source == null ? 16 : 15;
            if (voiceConnected) {
                var sbTracks = liveMedia.Where(t => t.audio_kind == "soundboard").OrderBy(t => t.track).Take(1).ToArray();
                int micSlots = Math.Max(0, microphoneLimit - sbTracks.Length);
                foreach (var mic in liveMedia.Where(t => t.audio_kind == "microphone" && t.member_id != ownMemberId).OrderBy(t => t.track).Take(micSlots)) {
                    watches.Add(new { microphone = new { audio=Publication(mic) } });
                    int userVol = GetUserVolume(mic.member_id);
                    if (userVol != 100) customTracks.Add(mic.track + "=" + userVol);
                }
                foreach (var sb in sbTracks) {
                    watches.Add(new { soundboard = new { audio=Publication(sb) } });
                    if (voicePrefs.SoundboardVolume != 100) customTracks.Add(sb.track + "=" + voicePrefs.SoundboardVolume);
                }
            }
            if (focus != null && focus.Source != null) {
                var src = focus.Source;
                var game = liveMedia.FirstOrDefault(t => t.track == src.game_audio_track && t.member_id == src.member_id && t.audio_kind == "game");
                if (game != null) watches.Add(new { game = new { audio=Publication(game), video=Publication(src) } });
            }
            string selection = new JavaScriptSerializer().Serialize(watches);
            if (selection == outputSelection) return;
            StopOutput(); outputSelection = selection;
            var args=new List<string>{"audio","mix",membership,room.channel_id.ToString(),selection,"86400",outputDevice};
            if(deafened) args.Add("--deafened");
            if(voicePrefs.GameVolume!=100 || voicePrefs.VoiceVolume!=100)
                args.AddRange(new[]{"--volumes",voicePrefs.VoiceVolume.ToString(),voicePrefs.GameVolume.ToString()});
            if(customTracks.Count>0)
                args.AddRange(new[]{"--track-volumes",String.Join(",",customTracks)});
            output = new MediaWorker(playerPath,args.ToArray(),this,MediaEvent);
        }
        void StopOutput() { playbackReady=false; if (output != null) output.Dispose(); output = null; outputSelection = null; }
        void LeaveVoice()
        {
            bool wasConnected = voiceConnected;
            if (microphone != null) microphone.Dispose();
            microphone = null; voiceConnected = false; deafened=false; muted=false; ownMic = null; talking = false; microphoneUsed=false;
            micReconnectAttempts = outputReconnectAttempts = 0;
            activeSoundboard = null;
            if (speakingMembers.Count > 0) { speakingMembers.Clear(); RepaintSpeakingIndicators(); }
            if (wasConnected) PlayDesktopChime("leave");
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
            if(voiceOptionsAnchor==audioOptionsButton)CloseVoiceOptions();
        }
        void MediaEvent(MediaWorker worker, string value)
        {
            if (value != null && value.StartsWith("speaking ")) {
                HandleSpeakingEvent(worker, value.Substring(9));
                return;
            }
            bool failed = value == "failed";
            if (worker == microphone) {
                if (value == "ready") {
                    micReconnectAttempts = 0;
                    microphone.Command("gain "+microphoneGain);
                    microphone.Command("dsp " + (voicePrefs.NoiseSuppression ? "1 " : "0 ") + voicePrefs.NoiseGateDb);
                    TransmitVoice();
                    mediaStatus.Text = "In voice.";
                    PlayDesktopChime("join");
                }
                else if (value == "aec-unavailable") { mediaStatus.Text = "In voice · Echo cancellation unavailable on this mic."; }
                else {
                    microphone.Dispose(); microphone=null; ownMic=null; talking=false;
                    speakingMembers.Remove(ownMemberId); RepaintSpeakingIndicators();
                    if (failed && voiceConnected && !desktopSuperseded && micReconnectAttempts < 3) {
                        int delayMs = micReconnectAttempts == 0 ? 1000 : micReconnectAttempts == 1 ? 2000 : 5000;
                        micReconnectAttempts++;
                        mediaStatus.Text = "Microphone reconnecting (" + micReconnectAttempts + "/3)…";
                        ScheduleMediaReconnect(true, delayMs);
                    } else {
                        muted=true;
                        mediaStatus.Text=failed ? "Microphone unavailable. Choose another device in Voice settings." : "Microphone ended.";
                        status.Text=mediaStatus.Text;
                    }
                }
            } else if (worker == screenShare) {
                if (value == "ready") mediaStatus.Text = "Sharing with this room.";
                else if (value == "audio-unavailable") mediaStatus.Text = "Sharing video. Selected app audio is unavailable.";
                else { StopShare(); mediaStatus.Text = failed ? "Share unavailable. Check Windows capture and AV1 encoder support." : "Sharing ended."; }
            } else if (worker == output && value == "ready") {
                outputReconnectAttempts = 0;
                playbackReady=true;
            }
            else if (worker == output) {
                output.Dispose(); output = null; outputSelection = null; playbackReady=false;
                if (failed && voiceConnected && !desktopSuperseded && outputReconnectAttempts < 3) {
                    int delayMs = outputReconnectAttempts == 0 ? 1000 : outputReconnectAttempts == 1 ? 2000 : 5000;
                    outputReconnectAttempts++;
                    mediaStatus.Text = "Audio output reconnecting (" + outputReconnectAttempts + "/3)…";
                    ScheduleMediaReconnect(false, delayMs);
                } else {
                    mediaStatus.Text = failed ? "Playback unavailable. Check the output device in Voice settings." : "Playback ended."; status.Text=mediaStatus.Text;
                }
            }
            RefreshMediaButtons();
        }
        static Form OptionsForm(string title, Font font, TableLayoutPanel fields) {
            var d = new Form { Text=title, Font=font, AutoScaleMode=AutoScaleMode.None, StartPosition=FormStartPosition.CenterParent,
                FormBorderStyle=FormBorderStyle.FixedDialog, MaximizeBox=false, MinimizeBox=false, ShowInTaskbar=false,
                AutoSize=true, AutoSizeMode=AutoSizeMode.GrowAndShrink, Padding=Dpi.Pad(12) };
            fields.AutoSize=true; fields.AutoSizeMode=AutoSizeMode.GrowAndShrink; fields.Dock=DockStyle.None;
            fields.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize)); fields.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,Dpi.S(300)));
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
        // One popover and the Settings page share VoiceFields. Every control applies at once,
        // so there is nothing to confirm or cancel; Escape or a click elsewhere only closes.
        PopoverForm voiceOptions;
        Control voiceOptionsAnchor;
        int voiceOptionsClosed;
        System.Threading.Tasks.Task VoiceOptions(Control anchor) {
            ToggleVoiceOptions(anchor);
            return System.Threading.Tasks.Task.FromResult(0);
        }
        void CloseVoiceOptions() { if(voiceOptions!=null)voiceOptions.Close(); }
        void ToggleVoiceOptions(Control anchor) {
            if(voiceOptions!=null) {
                bool same=voiceOptionsAnchor==anchor; CloseVoiceOptions();
                if(same)return;
            }
            // The click that dismissed the popover by deactivating it must not reopen it.
            else if(voiceOptionsAnchor==anchor && unchecked((uint)(Environment.TickCount-voiceOptionsClosed))<250)return;
            if(anchor.IsDisposed || IsDisposed)return;
            var d=BuildVoiceOptions(anchor,null);
            var owner=anchor.FindForm() ?? this;
            var handle=d.Handle; d.PerformLayout(); AnchorVoicePopover(d,anchor);
            if(Motion.Enabled)d.Opacity=0;
            d.Show(owner); AnchorVoicePopover(d,anchor); Motion.Reveal(d);
            d.SizeChanged+=(s,e)=>{ if(d.Visible && !anchor.IsDisposed)AnchorVoicePopover(d,anchor); };
        }
        PopoverForm BuildVoiceOptions(Control anchor,AudioDevice[] devices) {
            var d=new PopoverForm(this) {Text="Voice controls",Font=Font};
            var box=Stack();box.Dock=DockStyle.None;box.Location=new Point(Dpi.S(14),Dpi.S(10));
            box.MinimumSize=new Size(Dpi.S(VoiceFields.Column),0);box.MaximumSize=new Size(Dpi.S(VoiceFields.Column),0);
            var title=WorkspaceLabel("Voice controls",true);title.Font=new Font(Font.FontFamily,11.25f,FontStyle.Bold);
            title.Margin=Dpi.Pad(0,4,0,0);Append(box,title);
            var fields=new VoiceFields(this,devices);fields.View.Tag=fields;Append(box,fields.View);
            if(anchor==audioOptionsButton && membership!=null) {
                var more=ButtonFor("Voice & sharing settings");more.UseMnemonic=false;more.Dock=DockStyle.Top;more.Margin=Dpi.Pad(0,8,0,0);
                more.Click+=(s,e)=>{ d.Close(); BeginInvoke(new Action(()=>OpenSettings("Voice & sharing"))); };
                Append(box,more);
            }
            d.Controls.Add(box); PaintControls(d,palette.Raised);
            d.KeyDown+=(s,e)=>{
                if(e.KeyCode!=Keys.Escape || fields.DroppedDown)return;
                e.Handled=e.SuppressKeyPress=true; d.Close();
                if(!anchor.IsDisposed && anchor.CanFocus)anchor.Focus();
            };
            d.Deactivate+=(s,e)=>{ if(d.Visible && !fields.DroppedDown)d.Close(); };
            d.Shown+=(s,e)=>{ fields.FocusFirst(); RefreshVoiceDock(); };
            d.Disposed+=(s,e)=>{ if(voiceOptions==d){voiceOptions=null;voiceOptionsClosed=Environment.TickCount;if(!IsDisposed)RefreshVoiceDock();} };
            voiceOptions=d; voiceOptionsAnchor=anchor;
            return d;
        }
        // Embeds the same fields in a settings page. Disposing the returned control stops any
        // microphone test and applies a change that was still settling.
        Control BuildVoiceFields() { return new VoiceFields(this,null,true).View; }
        sealed class VoicePreferences
        {
            public int Schema=3;
            public string Input, Output;
            public int Gain=100;
            public bool PushToTalk, Echo;
            public int Join=1, VoiceVolume=100, GameVolume=100, SoundboardVolume=100, Fps=60, Bitrate=0;
            public bool SourceAudio=true, NoiseSuppression=true, Chimes=true, MinimizeToTray=false;
            public int NoiseGateDb=-48, PttKey=(int)Keys.RControlKey;
            public Dictionary<string,int> UserVolumes=new Dictionary<string,int>();
        }
        VoicePreferences voicePrefs=new VoicePreferences();
        static readonly string[] JoinOptions={"Listen only","Use microphone","Choose devices before joining"};
        static readonly int[] ShareRates={0,5,10,25,50,100}, ShareFrameRates={30,60,120};
        void PreferenceChoice(TableLayoutPanel panel,string title,string[] choices,int index,Action<int> change) {
            var field=Choice(title);field.Items.AddRange(choices);field.SelectedIndex=index;
            field.SelectionChangeCommitted+=(s,e)=>{change(field.SelectedIndex);QueueVoiceSave();};
            Append(panel,WorkspaceLabel(title,false));Append(panel,field);
        }
        bool? AskJoinVoice(string channelName){
            var fields=Grid(2,2);
            using(var dialog=OptionsForm("Join "+channelName,Font,fields)){
                var mic=Choice("Microphone");mic.Items.Add("Listen only");mic.Items.Add("System default");mic.SelectedIndex=0;
                Option(fields,0,"Microphone",mic);Confirm(dialog,fields,1,"Join voice");PaintControls(dialog,palette.Canvas);
                dialog.Shown+=async(s,e)=>{
                    try{var devices=await client.AudioDevices();if(dialog.IsDisposed)return;
                        foreach(var device in devices.Where(d=>d.direction=="Microphone"))mic.Items.Add(device);
                    }catch(IOException){/* The system default remains available. */}
                };
                if(dialog.ShowDialog(this)!=DialogResult.OK)return null;
                if(mic.SelectedIndex==0)return false;
                var picked=mic.SelectedItem as AudioDevice;inputDevice=picked==null?"default":picked.id;QueueVoiceSave();return true;
            }
        }
        Control PlaybackFields(){
            var box=Stack();var device=Choice("Audio output");
            Append(box,WorkspaceLabel("Audio output",false));Append(box,device);
            device.Items.Add(new AudioDevice {id="default",name="System default"});
            if(outputDevice!="default")device.Items.Add(new AudioDevice {id=outputDevice,name="Saved output"});
            device.SelectedIndex=device.Items.Count-1;
            device.SelectionChangeCommitted+=(s,e)=>ApplyVoiceOptions(inputDevice,((AudioDevice)device.SelectedItem).id,pushToTalk,echoCancellation,microphoneGain);
            LoadOutputs(device);
            VolumeField(box,"Voice volume",voicePrefs.VoiceVolume,v=>voicePrefs.VoiceVolume=v);
            VolumeField(box,"Game audio volume",voicePrefs.GameVolume,v=>voicePrefs.GameVolume=v);
            VolumeField(box,"Soundboard volume",voicePrefs.SoundboardVolume,v=>{
                voicePrefs.SoundboardVolume=v;
                if(output!=null) foreach(var sb in liveMedia.Where(t=>t.audio_kind=="soundboard")) output.Command("track-volume "+sb.track+" "+v);
            }, 200);
            var chimesCheck=new ThemedCheck {Text="Play join, leave & mute chimes",AutoSize=true,Checked=voicePrefs.Chimes,Margin=Dpi.Pad(0,10,0,0)};
            chimesCheck.CheckedChanged+=(s,e)=>{voicePrefs.Chimes=chimesCheck.Checked;QueueVoiceSave();};
            Append(box,chimesCheck);
            var trayCheck=new ThemedCheck {Text="Minimize to system tray when closing",AutoSize=true,Checked=voicePrefs.MinimizeToTray,Margin=Dpi.Pad(0,6,0,0)};
            trayCheck.CheckedChanged+=(s,e)=>{voicePrefs.MinimizeToTray=trayCheck.Checked;QueueVoiceSave();};
            Append(box,trayCheck);
            var startupCheck=new ThemedCheck {Text="Launch Noise when Windows starts",AutoSize=true,Checked=IsLaunchOnStartupEnabled(),Margin=Dpi.Pad(0,6,0,0)};
            startupCheck.CheckedChanged+=(s,e)=>SetLaunchOnStartup(startupCheck.Checked);
            Append(box,startupCheck);
            return box;
        }
        async void LoadOutputs(ComboBox field){
            try{
                var devices=await client.AudioDevices();if(field.IsDisposed || field.DroppedDown)return;
                foreach(var d in devices.Where(d=>d.direction!="Microphone" && d.id!="default")){
                    var found=field.Items.Cast<AudioDevice>().FirstOrDefault(old=>old.id==d.id);
                    if(found!=null)field.Items[field.Items.IndexOf(found)]=d;else field.Items.Add(d);
                }
                field.SelectedItem=field.Items.Cast<AudioDevice>().FirstOrDefault(d=>d.id==outputDevice);
            }catch(IOException){/* Keep the saved output and system default available. */}
        }
        void VolumeField(TableLayoutPanel box,string name,int level,Action<int> assign,int max=100){
            var label=WorkspaceLabel(name+" · "+level+"%",false);Append(box,label);
            var slider=new GainSlider {AccessibleName=name,Colors=palette,Minimum=0,Maximum=max,Value=Math.Max(0,Math.Min(max,level)),LargeChange=10,SmallChange=1,Dock=DockStyle.Top};
            slider.ValueChanged+=(s,e)=>{label.Text=name+" · "+slider.Value+"%";assign(slider.Value);SendVolumes();QueueVoiceSave();};
            Append(box,slider);
        }
        void SendVolumes(){if(output!=null)output.Command("volumes "+voicePrefs.VoiceVolume+" "+voicePrefs.GameVolume);SyncStreamAudioControls();}
        Control ShareFields(){
            var box=Stack();var hint=LabelFor("Defaults for your next share.");hint.Tag="muted";Append(box,hint);
            PreferenceChoice(box,"Frame rate",ShareFrameRates.Select(f=>f+" fps").ToArray(),Array.IndexOf(ShareFrameRates,voicePrefs.Fps),i=>voicePrefs.Fps=ShareFrameRates[i]);
            PreferenceChoice(box,"Maximum bitrate",ShareRates.Select(r=>r==0?"Automatic":r+" Mbps").ToArray(),Array.IndexOf(ShareRates,voicePrefs.Bitrate),i=>voicePrefs.Bitrate=ShareRates[i]);
            var audio=new ThemedCheck {Text="Include source audio when available",AutoSize=true,Checked=voicePrefs.SourceAudio,Margin=Dpi.Pad(0,12,0,0)};
            audio.CheckedChanged+=(s,e)=>{voicePrefs.SourceAudio=audio.Checked;QueueVoiceSave();};Append(box,audio);
            return box;
        }
        readonly Timer voiceSaveTimer=new Timer {Interval=300};
        string VoiceSettingsPath {get {return Path.Combine(profiles,"voice-settings.json");}}
        void LoadVoicePreferences()
        {
            try{
                if(File.Exists(VoiceSettingsPath) && new FileInfo(VoiceSettingsPath).Length<=65536){
                    var p=new JavaScriptSerializer().Deserialize<VoicePreferences>(File.ReadAllText(VoiceSettingsPath));
                    if(p!=null){inputDevice=p.Input;outputDevice=p.Output??"default";microphoneGain=Math.Max(0,Math.Min(200,p.Gain));pushToTalk=p.PushToTalk;echoCancellation=p.Echo;
                        if(p.Schema<2 && p.Join==0) p.Join=1;
                        if(p.Schema<3) { p.SoundboardVolume=100; p.NoiseSuppression=true; p.NoiseGateDb=-48; p.Chimes=true; p.PttKey=(int)Keys.RControlKey; }
                        p.Schema=3;
                        p.Join=p.Join>=0 && p.Join<JoinOptions.Length?p.Join:1;
                        p.VoiceVolume=Math.Max(0,Math.Min(100,p.VoiceVolume));p.GameVolume=Math.Max(0,Math.Min(100,p.GameVolume));
                        p.SoundboardVolume=Math.Max(0,Math.Min(200,p.SoundboardVolume));
                        p.NoiseGateDb=Math.Max(-80,Math.Min(-10,p.NoiseGateDb));
                        if(!ShareFrameRates.Contains(p.Fps))p.Fps=60;if(!ShareRates.Contains(p.Bitrate))p.Bitrate=0;
                        if(p.UserVolumes==null)p.UserVolumes=new Dictionary<string,int>();
                        voicePrefs=p;}
                }
            }catch(IOException){}catch(UnauthorizedAccessException){}catch(ArgumentException){}catch(InvalidOperationException){}
            voiceSaveTimer.Tick+=(s,e)=>SaveVoicePreferences();
            Disposed+=(s,e)=>{if(voiceSaveTimer.Enabled)SaveVoicePreferences();voiceSaveTimer.Dispose();};
            SyncStreamAudioControls();
        }
        void QueueVoiceSave(){voiceSaveTimer.Stop();voiceSaveTimer.Start();}
        void SaveVoicePreferences()
        {
            voiceSaveTimer.Stop();
            var p=voicePrefs;p.Schema=3;p.Input=inputDevice;p.Output=outputDevice;p.Gain=microphoneGain;p.PushToTalk=pushToTalk;p.Echo=echoCancellation;
            try{SaveLocalJson(VoiceSettingsPath,p);}
            catch(IOException){status.Text="Voice settings apply for this session. Could not save them on this device.";}
            catch(UnauthorizedAccessException){status.Text="Voice settings apply for this session. Could not save them on this device.";}
        }
        void SetMicrophoneGain(int level)
        {
            microphoneGain=Math.Max(0,Math.Min(200,level));
            QueueVoiceSave();
            if(microphone!=null)microphone.Command("gain "+microphoneGain);
        }
        void ApplyVoiceOptions(string newInput,string newOutput,bool push,bool echo,int level)
        {
            bool outputChanged=newOutput!=outputDevice, modeChanged=pushToTalk!=push;
            bool deviceChanged=inputDevice!=newInput;
            bool inputChanged=deviceChanged || echoCancellation!=echo || (echo && outputChanged);
            inputDevice=newInput;outputDevice=newOutput;pushToTalk=push;echoCancellation=echo;microphoneGain=level;
            QueueVoiceSave();
            if(!voiceConnected)return;
            if(outputChanged || output==null){StopOutput();RefreshOutput();}
            if(modeChanged){talking=false; muted=!pushToTalk;}
            // Picking a microphone while already in voice activates it; picking Listen only closes it.
            if(newInput==null || (inputChanged && microphone!=null) || (microphone==null && (microphoneUsed || deviceChanged))) {
                if(microphone!=null)microphone.Dispose();microphone=null;ownMic=null;
                if(newInput!=null){if(!modeChanged && !pushToTalk)muted=false; StartMicrophone();}
            }
            if(microphone!=null)microphone.Command("gain "+microphoneGain);
            TransmitVoice();RefreshMediaButtons();
        }
        void StartVoice(string input, string playback, bool push, bool echo, bool startMuted=false,bool capture=true)
        {
            var room=mediaRoom;
            if (room == null || membership == null) return;
            outputDevice=playback; inputDevice=input; voiceConnected=true; muted=startMuted; pushToTalk=push; talking=false;
            echoCancellation=echo;
            try {
                StopOutput(); RefreshOutput();
                if (capture && input != null) {
                    StartMicrophone();
                } else mediaStatus.Text="Listening to this room.";
            } catch { LeaveVoice(); throw; }
            RefreshMediaButtons();
        }
        void StartMicrophone()
        {
            if (microphone!=null) { microphone.Dispose(); microphone=null; }
            ownMic=FreeTrack(); talking=false; microphoneUsed=true;
            var room=mediaRoom;
            var args=new List<string> { "audio","mic",membership,room.channel_id.ToString(),ownMic.ToString(),"86400",inputDevice };
            if (echoCancellation) args.AddRange(new[] { "--aec",outputDevice });
            args.Add("--controlled");
            if (voicePrefs.NoiseSuppression) args.Add("--noise-suppress");
            args.AddRange(new[] { "--noise-gate", voicePrefs.NoiseGateDb.ToString() });
            microphone=new MediaWorker(playerPath,args.ToArray(),this,MediaEvent);
            mediaStatus.Text="Connecting microphone…";
        }
        sealed class ProcessChoice {
            public int Pid; public long Started; public string Title;
            public override string ToString() { return Title; }
        }
        void ShareOptions() {
            var fields=Grid(2,7);
            using (var d=OptionsForm("Share screen",Font,fields)) {
                var color=Choice("Source colour"); color.Items.AddRange(new[] {"SDR","HDR"}); color.SelectedIndex=0;
                var fps=Choice("Frame rate"); fps.Items.AddRange(new[] {"30","60","120"}); fps.SelectedItem=voicePrefs.Fps.ToString();
                var rate=new NumericUpDown { Minimum=1, Maximum=1000, Value=voicePrefs.Bitrate==0 ? 20 : voicePrefs.Bitrate };
                var mode=Choice("Bitrate mode"); mode.Items.AddRange(new[] {"Auto","Manual"}); mode.SelectedIndex=voicePrefs.Bitrate==0 ? 0 : 1;
                var audio=Choice("App to share audio from"); audio.Items.Add("No app audio"); audio.SelectedIndex=0;
                var include=new ThemedCheck {Text="Include source audio when available",AutoSize=true,Checked=voicePrefs.SourceAudio};
                audio.Enabled=include.Checked;include.CheckedChanged+=(s,e)=>audio.Enabled=include.Checked;
                int self;
                using(var current = Process.GetCurrentProcess()) self = current.Id;
                foreach(var p in Process.GetProcesses()) using(p) { try {
                    if (p.Id != self && p.MainWindowHandle != IntPtr.Zero && p.MainWindowTitle.Length != 0)
                        audio.Items.Add(new ProcessChoice { Pid=p.Id, Started=p.StartTime.ToUniversalTime().Ticks,
                            Title=p.ProcessName+" — "+p.MainWindowTitle });
                } catch (InvalidOperationException) {} catch (System.ComponentModel.Win32Exception) {} }
                Option(fields,0,"Colour",color); Option(fields,1,"Frames per second",fps); Option(fields,2,"Target Mbps",rate);
                Option(fields,3,"Bitrate mode",mode);Option(fields,4,"Audio",include);Option(fields,5,"Share audio from",audio);
                Confirm(d,fields,6,"Choose window or screen…"); PaintControls(d,palette.Canvas);
                if (d.ShowDialog(this) != DialogResult.OK) return;
                StartShare(color.Text.ToLowerInvariant(),fps.Text,((int)rate.Value*1000).ToString(),mode.Text.ToLowerInvariant(),include.Checked ? audio.SelectedItem as ProcessChoice : null);
            }
        }
        void StartShare(string color,string fps,string rate,string mode,ProcessChoice game) {
            var room=mediaRoom;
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

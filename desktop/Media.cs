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
        readonly VoiceIconButton voiceButton = new VoiceIconButton("leave"), muteButton = new VoiceIconButton("mic"),
            shareButton = new VoiceIconButton("share"), deafenButton = new VoiceIconButton("headset"), audioOptionsButton = new VoiceIconButton("settings");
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
                } else if (!pushToTalk) { muted=!muted; TransmitVoice(); }
                RefreshMediaButtons();
            };
            deafenButton.Click += (s,e) => SetDeafened(!deafened);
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
            deafened=next; talking=false; TransmitVoice();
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
                    if (source == null || !liveMedia.Any(t => t.track == source.game_audio_track && t.member_id == source.member_id &&
                        t.kind == "audio" && t.audio_kind == "game" && t.codec == "opus")) continue;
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
            var room = mediaRoom;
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
            var args=new List<string>{"audio","mix",membership,room.channel_id.ToString(),selection,"86400",outputDevice};
            if(deafened) args.Add("--deafened");
            if(voicePrefs.GameVolume!=100 || voicePrefs.VoiceVolume!=100)
                args.AddRange(new[]{"--volumes",voicePrefs.VoiceVolume.ToString(),voicePrefs.GameVolume.ToString()});
            output = new MediaWorker(playerPath,args.ToArray(),this,MediaEvent);
        }
        void StopOutput() { playbackReady=false; if (output != null) output.Dispose(); output = null; outputSelection = null; }
        void LeaveVoice()
        {
            if (microphone != null) microphone.Dispose();
            microphone = null; voiceConnected = false; deafened=false; ownMic = null; talking = false; microphoneUsed=false;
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
            bool failed = value == "failed";
            if (worker == microphone) {
                if (value == "ready") { microphone.Command("gain "+microphoneGain); TransmitVoice(); mediaStatus.Text = "In voice."; }
                else {
                    microphone.Dispose(); microphone=null; ownMic=null; talking=false; muted=true;
                    mediaStatus.Text=failed ? "Microphone unavailable. Choose another device in Voice settings." : "Microphone ended.";
                    status.Text=mediaStatus.Text;
                }
            } else if (worker == screenShare) {
                if (value == "ready") mediaStatus.Text = "Sharing with this room.";
                else if (value == "audio-unavailable") mediaStatus.Text = "Sharing video. Selected app audio is unavailable.";
                else { StopShare(); mediaStatus.Text = failed ? "Share unavailable. Check Windows capture and AV1 encoder support." : "Sharing ended."; }
            } else if (worker == output && value == "ready") { playbackReady=true; }
            else if (worker == output) {
                output.Dispose(); output = null; playbackReady=false;
                mediaStatus.Text = failed ? "Playback unavailable. Check the output device in Voice settings." : "Playback ended."; status.Text=mediaStatus.Text;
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
            var box=Stack();box.Dock=DockStyle.None;box.Location=new Point(14,10);
            box.MinimumSize=new Size(VoiceFields.Column,0);box.MaximumSize=new Size(VoiceFields.Column,0);
            var title=WorkspaceLabel("Voice controls",true);title.Font=new Font(Font.FontFamily,11.25f,FontStyle.Bold);
            title.Margin=new Padding(0,4,0,0);Append(box,title);
            var fields=new VoiceFields(this,devices);fields.View.Tag=fields;Append(box,fields.View);
            if(anchor==audioOptionsButton && membership!=null) {
                var more=ButtonFor("Voice & sharing settings");more.UseMnemonic=false;more.Dock=DockStyle.Top;more.Margin=new Padding(0,8,0,0);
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
            public string Input, Output;
            public int Gain=100;
            public bool PushToTalk, Echo;
            public int Join=0, VoiceVolume=100, GameVolume=100, Fps=60, Bitrate=0;
            public bool SourceAudio=true;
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
        void VolumeField(TableLayoutPanel box,string name,int level,Action<int> assign){
            var label=WorkspaceLabel(name+" · "+level+"%",false);Append(box,label);
            var slider=new GainSlider {AccessibleName=name,Colors=palette,Minimum=0,Maximum=100,Value=level,LargeChange=10,SmallChange=1,Dock=DockStyle.Top};
            slider.ValueChanged+=(s,e)=>{label.Text=name+" · "+slider.Value+"%";assign(slider.Value);SendVolumes();QueueVoiceSave();};
            Append(box,slider);
        }
        void SendVolumes(){if(output!=null)output.Command("volumes "+voicePrefs.VoiceVolume+" "+voicePrefs.GameVolume);SyncStreamAudioControls();}
        Control ShareFields(){
            var box=Stack();var hint=LabelFor("Defaults for your next share.");hint.Tag="muted";Append(box,hint);
            PreferenceChoice(box,"Frame rate",ShareFrameRates.Select(f=>f+" fps").ToArray(),Array.IndexOf(ShareFrameRates,voicePrefs.Fps),i=>voicePrefs.Fps=ShareFrameRates[i]);
            PreferenceChoice(box,"Maximum bitrate",ShareRates.Select(r=>r==0?"Automatic":r+" Mbps").ToArray(),Array.IndexOf(ShareRates,voicePrefs.Bitrate),i=>voicePrefs.Bitrate=ShareRates[i]);
            var audio=new ThemedCheck {Text="Include source audio when available",AutoSize=true,Checked=voicePrefs.SourceAudio,Margin=new Padding(0,12,0,0)};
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
                        p.Join=p.Join>=0 && p.Join<JoinOptions.Length?p.Join:0;
                        p.VoiceVolume=Math.Max(0,Math.Min(100,p.VoiceVolume));p.GameVolume=Math.Max(0,Math.Min(100,p.GameVolume));
                        if(!ShareFrameRates.Contains(p.Fps))p.Fps=60;if(!ShareRates.Contains(p.Bitrate))p.Bitrate=0;voicePrefs=p;}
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
            var p=voicePrefs;p.Input=inputDevice;p.Output=outputDevice;p.Gain=microphoneGain;p.PushToTalk=pushToTalk;p.Echo=echoCancellation;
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
            bool inputChanged=inputDevice!=newInput || echoCancellation!=echo || (echo && outputChanged);
            inputDevice=newInput;outputDevice=newOutput;pushToTalk=push;echoCancellation=echo;microphoneGain=level;
            QueueVoiceSave();
            if(!voiceConnected)return;
            if(outputChanged || output==null){StopOutput();RefreshOutput();}
            if(modeChanged){talking=false; muted=!pushToTalk;}
            // A preference never opens a microphone on its own: only one this voice session
            // already used is reopened. Otherwise the choice waits for the microphone button.
            if(newInput==null || (inputChanged && microphone!=null) || (microphone==null && microphoneUsed)) {
                if(microphone!=null)microphone.Dispose();microphone=null;ownMic=null;
                if(newInput!=null)StartMicrophone();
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

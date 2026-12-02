using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        async Task<string> MediaLog(string role, Func<string,bool> done, [System.Runtime.CompilerServices.CallerLineNumber] int assertion=0) {
            string path=Path.Combine(profiles,"media-check-"+role+".txt");
            string text="";
            for (int i=0; i<100; i++) {
                try {
                    if (File.Exists(path)) using(var reader=new StreamReader(new FileStream(path,FileMode.Open,FileAccess.Read,FileShare.ReadWrite)))
                        text=reader.ReadToEnd();
                } catch (IOException) {}
                if (done(text)) return text;
                await Task.Delay(40);
            }
            throw new Exception("Timed out checking "+role+" at MediaCheck.cs line "+assertion+". Synthetic worker log: "+text.TrimEnd());
        }
        static void Press(Button button) {
            typeof(Button).GetMethod("OnClick",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance).Invoke(button,new object[]{EventArgs.Empty});
        }
        static async Task MeterShows(VoiceFields fields,MeterState state,string step) {
            for(int i=0;i<150 && fields.Meter.State!=state;i++)await Task.Delay(40);
            Check(fields.Meter.State==state,step+" (meter "+fields.Meter.State+", "+fields.Status+")");
        }
        // Every microphone here is a synthetic worker in this executable; no audio device is opened.
        async Task CheckVoiceSettings() {
            Motion.Forced=false;
            using(var surface=new Form {Opacity=.4}) {
                Motion.Reveal(surface);
                Check(surface.Opacity==1,"popovers appear at once when animation is off");
            }
            Func<string,AudioDevice> mic=id=>new AudioDevice {id=id,name=id,direction="Microphone"};
            var devices=new[]{mic("synthetic-steady"),mic("synthetic-silent"),mic("synthetic-loud"),mic("synthetic-broken"),
                new AudioDevice {id="synthetic-output",name="Synthetic output",direction="Output"}};
            string wasInput=inputDevice,wasOutput=outputDevice;bool wasPush=pushToTalk,wasEcho=echoCancellation;int wasGain=microphoneGain;
            var fields=new VoiceFields(this,devices) {QuietAfter=150};
            var view=fields.View;
            var input=Setting<ComboBox>(view,"Microphone");var gain=Setting<TrackBar>(view,"Microphone gain");
            var test=Descendants(view).OfType<Button>().Single();
            Func<string,int> at=id=>input.Items.IndexOf(input.Items.OfType<AudioDevice>().Single(d=>d.id==id));
            Check(test.Text=="Test microphone" && !test.Enabled && input.SelectedIndex==0 && !fields.Testing && microphone==null &&
                fields.Meter.State==MeterState.Idle,"voice settings open without touching a microphone");
            Check(Descendants(view).OfType<ComboBox>().Select(c=>c.AccessibleName).SequenceEqual(new[]{"Microphone","Audio output","Transmit"}) &&
                Descendants(view).OfType<CheckBox>().Single().Text=="Echo cancellation","voice fields follow the web order");
            input.SelectedIndex=at("synthetic-steady");
            Check(inputDevice==null,"a device change settles before it applies");
            fields.Flush();
            Check(inputDevice=="synthetic-steady" && microphone==null && !fields.Testing && test.Enabled,"choosing a device saves it without opening it");
            gain.Value=60;
            Check(microphoneGain==60,"gain applies as it moves");
            Setting<ComboBox>(view,"Transmit").SelectedIndex=1;
            Check(pushToTalk,"transmit mode applies at once");
            Press(test);
            await MeterShows(fields,MeterState.Live,"synthetic microphone test shows a level");
            Check(fields.Testing && test.Text=="Stop mic test" && fields.Meter.Percent>0 && fields.Status.StartsWith("Listening"),"live level and status");
            int before=fields.Meter.Percent; gain.Value=120;
            Check(fields.Meter.Percent>before,"the meter follows the gain slider");
            Press(test);
            Check(!fields.Testing && fields.Meter.State==MeterState.Idle && test.Text=="Test microphone","stopping the test releases the worker");
            input.SelectedIndex=at("synthetic-silent");fields.Flush();Press(test);
            await MeterShows(fields,MeterState.Quiet,"a silent microphone is called out");
            Check(fields.Status.StartsWith("No sound yet") && fields.Meter.Percent==0,"quiet status");
            input.SelectedIndex=at("synthetic-loud");
            Check(!fields.Testing,"changing device stops the running test");
            fields.Flush();gain.Value=100;Press(test);
            await MeterShows(fields,MeterState.Loud,"clipping is called out");
            Press(test);
            input.SelectedIndex=at("synthetic-broken");fields.Flush();Press(test);
            await MeterShows(fields,MeterState.Failed,"an unavailable microphone reports an error");
            Check(!fields.Testing && fields.Status.StartsWith("Could not open") && test.Text=="Test microphone","error state can be retried");
            input.SelectedIndex=at("synthetic-steady");fields.Flush();
            Check(fields.Meter.State==MeterState.Idle,"choosing another device clears the error");
            Press(test);
            await MeterShows(fields,MeterState.Live,"retry after an error");
            input.SelectedIndex=0;
            view.Dispose();
            Check(!fields.Testing && inputDevice==null,"closing settings ends the test and keeps the last choice");
            ApplyVoiceOptions(wasInput,wasOutput,wasPush,wasEcho,wasGain);
            Motion.Forced=null;
        }
        async Task CheckMediaControls() {
            var conversation=selected;
            var room=mediaRoom;
            Check(voiceConnected && microphone!=null && ownMic.HasValue,"joining voice with default setting opens the microphone");
            LeaveVoice();
            ApplyVoiceOptions(null,"default",false,false,100);
            await CheckVoiceSettings();
            ApplyVoiceOptions("synthetic-steady","default",false,false,71);
            SaveVoicePreferences();
            var savedPrefs=new System.Web.Script.Serialization.JavaScriptSerializer().Deserialize<VoicePreferences>(File.ReadAllText(VoiceSettingsPath));
            Check(savedPrefs.Input=="synthetic-steady" && savedPrefs.Gain==71 && savedPrefs.Join==1,"voice settings persist on this device with microphone join default");
            voicePrefs.Join=0;
            await JoinVoiceChannel(room);
            await MediaLog("mix",s=>s.Contains("[]"));
            Check(voiceConnected && microphone==null && selected==conversation && viewingVoice, "listen-only join preserves chat and keeps microphone off");
            voicePrefs.Join=1;
            using (var settings=new SettingsView(this,"Voice & sharing")) {
                Press(Descendants(settings).OfType<Button>().Single(b=>b.Text=="Playback"));
                Setting<TrackBar>(settings,"Voice volume").Value=75;
                Setting<TrackBar>(settings,"Game audio volume").Value=50;
                await MediaLog("mix",s=>s.Contains("volumes 75 50\n"));
                Setting<TrackBar>(settings,"Voice volume").Value=100;
                Setting<TrackBar>(settings,"Game audio volume").Value=100;
                Press(Descendants(settings).OfType<Button>().Single(b=>b.Text=="Screen sharing"));
                var rate=Setting<ComboBox>(settings,"Frame rate");
                rate.SelectedIndex=2;
                typeof(ComboBox).GetMethod("OnSelectionChangeCommitted",System.Reflection.BindingFlags.NonPublic|System.Reflection.BindingFlags.Instance)
                    .Invoke(rate,new object[]{EventArgs.Empty});
                Descendants(settings).OfType<CheckBox>().Single().Checked=false;
                SaveVoicePreferences();
                savedPrefs=new System.Web.Script.Serialization.JavaScriptSerializer().Deserialize<VoicePreferences>(File.ReadAllText(VoiceSettingsPath));
                Check(savedPrefs.Fps==120 && !savedPrefs.SourceAudio,"next-share preferences persist without starting capture");
            }
            ApplyVoiceOptions(null,"default",false,false,100);
            Check(microphone==null && ownMic==null,"choosing Listen only closes the microphone");
            var popup=BuildVoiceOptions(audioOptionsButton,new AudioDevice[0]);
            var quick=(VoiceFields)Descendants(popup).Single(c=>c.Tag is VoiceFields).Tag;
            var names=Descendants(popup).OfType<Button>().Select(b=>b.Text).ToArray();
            int expectedPopupW=Dpi.S(VoiceFields.Column)+Dpi.S(14)*2;
            Check(!names.Contains("Apply") && !names.Contains("Cancel") && names.Contains("Voice & sharing settings") &&
                popup.PreferredSize.Width==expectedPopupW,"quick voice popover is one scaled column without confirm buttons ("+popup.PreferredSize.Width+" vs "+expectedPopupW+")");
            Setting<ComboBox>(popup,"Microphone").SelectedIndex=1;quick.Flush();
            Check(inputDevice=="default" && microphone!=null && ownMic.HasValue,"picking a microphone while in voice activates it immediately");
            Setting<ComboBox>(popup,"Microphone").SelectedIndex=0;
            popup.Dispose();
            Check(inputDevice==null && microphone==null && voiceOptions==null,"closing the popover applies the pending choice");
            SetDeafened(true);
            await MediaLog("mix",s=>s.Contains("\ndeafen\n"));
            SetDeafened(false);
            await MediaLog("mix",s=>s.Contains("\ndeafen\nundeafen\n"));
            var remotePeer=new Member { member_id=888, display_name="Remote peer", rank="member", bio="Plays late night co-op", joined_at=1700000000, account=true };
            directory[888]=remotePeer;
            MediaPresence(new[] { new Track { track=44, generation=201, member_id=888, kind="audio", codec="opus", audio_kind="microphone" } });
            await MediaLog("mix",s=>s.Contains("\"track\":44"));
            using (var profile=BuildMemberProfilePopover(remotePeer)) {
                Check(Setting<Label>(profile,"Member bio").Text=="Plays late night co-op","member profile shows bio");
                var userSlider=Setting<TrackBar>(profile,"User volume");
                userSlider.Value=165;
                Check(GetUserVolume(888)==165,"member profile slider updates per-user volume");
                await MediaLog("mix",s=>s.Contains("\ntrack-volume 44 165\n"));
                Press(Descendants(profile).OfType<Button>().Single(b=>b.Text=="Mute"));
                Check(GetUserVolume(888)==0,"member profile mute sets volume to 0");
                await MediaLog("mix",s=>s.Contains("\ntrack-volume 44 0\n"));
                Press(Descendants(profile).OfType<Button>().Single(b=>b.Text=="Reset 100%"));
                Check(GetUserVolume(888)==100,"member profile reset restores 100%");
                await MediaLog("mix",s=>s.Contains("\ntrack-volume 44 100\n"));
            }
            directory.Remove(888);
            MediaPresence(new Track[0]);
            LeaveVoice();
            StartVoice("default","default",true,false);
            await MediaLog("mic",s=>s.Contains("mute\n"));
            Check(voiceConnected && pushToTalk && ownMic.HasValue, "push to talk starts muted");
            talking=true; TransmitVoice();
            await MediaLog("mic",s=>s.Contains("\nunmute\n"));
            ReleaseTalk();
            await MediaLog("mic",s=>s.Contains("\nunmute\nmute\n"));
            ApplyVoiceOptions("default","default",true,false,80);
            await MediaLog("mic",s=>s.Contains("gain 80\n"));
            var live=new VoiceFields(this,new AudioDevice[0]);
            Setting<TrackBar>(live.View,"Microphone gain").Value=65;
            await MediaLog("mic",s=>s.Contains("gain 65\n"));
            Check(!live.Testing && ownMic.HasValue,"live gain reaches the open microphone without a test");
            talking=true;TransmitVoice();
            await MediaLog("mic",s=>s.EndsWith("unmute\n"));
            var localTest=Descendants(live.View).OfType<Button>().Single();
            Press(localTest);
            await MeterShows(live,MeterState.Live,"local test receives samples during a call");
            await MediaLog("mic",s=>s.EndsWith("mute\n") && !s.EndsWith("unmute\n"));
            Press(localTest);
            await MediaLog("mic",s=>s.EndsWith("unmute\n"));
            ReleaseTalk();
            Setting<TrackBar>(live.View,"Microphone gain").Value=80;
            Descendants(live.View).OfType<CheckBox>().Single().Checked=true;
            Check(!echoCancellation,"echo cancellation settles before restarting the microphone");
            live.View.Dispose();
            Check(echoCancellation,"closing settings applies a settling change");
            ApplyVoiceOptions("default","default",true,true,80);
            await MediaLog("mic",s=>s.Contains("|--aec|default|--controlled"));
            ApplyVoiceOptions("default","default",false,true,80);
            Check(muted,"open mic after push-to-talk starts muted");
            SetDeafened(true);SetDeafened(false);
            Check(muted,"undeafen restores prior microphone mute choice");
            string prior=await MediaLog("mic",s=>s.Contains("|--aec|default|--controlled"));
            muted=false;TransmitVoice(); SetDeafened(true);
            await MediaLog("mic",s=>s.Substring(prior.Length).Contains("unmute\nmute\n"));
            ApplyVoiceOptions("default","synthetic-output",false,true,80);
            await MediaLog("mix",s=>s.Contains("|synthetic-output|--deafened"));
            SetDeafened(false);
            await MediaLog("mic",s=>s.EndsWith("unmute\n"));
            StartShare("sdr","60","20000","auto",null);
            await MediaLog("share-picker",s=>s.Contains("|sdr|60|20000|auto"));
            Check(screenShare!=null && ownVideo!=ownMic && ownGame==null,"explicit picker and no implicit game audio");
            StopShare();
            await MediaLog("share-picker",s=>s.EndsWith("closed\n"));
            Check(microphone!=null, "stopping a share preserves voice");
            EndRoomMedia();
            await MediaLog("mic",s=>s.EndsWith("closed\n"));
            Check(!voiceConnected && microphone==null && output==null && screenShare==null,"room cleanup releases all helpers");
            var video = new Track { track=33, generation=101, member_id=999, kind="video", codec="av1", game_audio_track=34 };
            var game = new Track { track=34, generation=102, member_id=999, kind="audio", codec="opus", audio_kind="game" };
            watchedSources = new[] { video };
            MediaPresence(new[] { video,game });
            Check(output == null && gameFocus.Items.Count == 2, "watching keeps game audio off until chosen");
            Press(streamGameAudioBtn);
            Check(streamGameAudioBtn.AccessibleName == "Mute game", "overlay toggles the linked source audio");
            streamVolSlider.Value = 63;
            Check(voicePrefs.GameVolume == 63, "overlay updates the shared game volume");
            await MediaLog("mix",s=>s.Contains("\"generation\":101") && s.Contains("\"generation\":102"));
            Check(!voiceConnected && microphone == null && output != null, "game listening needs no microphone");
            var replacement = new Track { track=33, generation=103, member_id=998, kind="video", codec="av1" };
            MediaPresence(new[] { replacement });
            Check(output == null && gameFocus.Items.Count == 1, "source replacement silences the selected game");
        }
    }

    internal static class MediaCheck
    {
        public static bool Run(string[] args) {
            bool picker=args.Length>=8 && args[0]=="share-picker";
            bool audio=args.Length>=6 && args[0]=="audio" && (args[1]=="mix"||args[1]=="mic");
            if (args.Length==5 && args[0]=="audio" && args[1]=="check-mic") {
                // Stands in for the capture helper: fixed levels, and it ends when stdin closes.
                if (args[2]=="synthetic-broken") Environment.Exit(3);
                int peak=args[2]=="synthetic-silent" ? 0 : args[2]=="synthetic-loud" ? 100 : 30;
                Console.WriteLine("ready");
                var closed=Task.Run(()=>{ while(Console.ReadLine()!=null){} });
                try { while(!closed.Wait(40)) Console.WriteLine("peak "+peak); } catch(IOException) {}
                return true;
            }
            if (!picker && !audio) return false;
            string path=Path.Combine(Path.GetDirectoryName(args[picker ? 1 : 2]),"media-check-"+(picker ? "share-picker" : args[1])+".txt");
            using(var log=new StreamWriter(new FileStream(path,FileMode.Append,FileAccess.Write,FileShare.ReadWrite))) {
                log.AutoFlush=true;log.NewLine="\n";
                log.WriteLine(String.Join("|",args.Skip(picker ? 2 : 3)));
                Console.WriteLine("ready");
                string line;
                while ((line=Console.ReadLine())!=null) log.WriteLine(line);
                log.WriteLine("closed");
            }
            return true;
        }
    }
}

using System;
using System.IO;
using System.Linq;
using System.Threading.Tasks;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        async Task<string> MediaLog(string role, Func<string,bool> done) {
            string path=Path.Combine(profiles,"media-check-"+role+".txt");
            for (int i=0; i<100; i++) {
                string text="";
                try { if (File.Exists(path)) text=File.ReadAllText(path); } catch (IOException) {}
                if (done(text)) return text;
                await Task.Delay(40);
            }
            throw new Exception("Timed out checking "+role);
        }
        async Task CheckMediaControls() {
            StartVoice(null,"default",false,false);
            await MediaLog("mix",s=>s.Contains("[]"));
            Check(voiceConnected && microphone==null, "receive-only join opens no microphone");
            LeaveVoice();
            StartVoice("default","default",true,false);
            await MediaLog("mic",s=>s.Contains("mute\n"));
            Check(voiceConnected && pushToTalk && ownMic.HasValue, "push to talk starts muted");
            talking=true; TransmitVoice();
            await MediaLog("mic",s=>s.Contains("\nunmute\n"));
            ReleaseTalk();
            await MediaLog("mic",s=>s.Contains("\nunmute\nmute\n"));
            gain.Value=80;
            await MediaLog("mic",s=>s.Contains("gain 80\n"));
            liveEcho.Checked=true;
            await MediaLog("mic",s=>s.Contains("|--aec|default|--controlled"));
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
            gameFocus.SelectedIndex = 1;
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
            if (!picker && !audio) return false;
            string path=Path.Combine(Path.GetDirectoryName(args[picker ? 1 : 2]),"media-check-"+(picker ? "share-picker" : args[1])+".txt");
            File.AppendAllText(path,String.Join("|",args.Skip(picker ? 2 : 3))+"\n");
            Console.WriteLine("ready");
            string line;
            while ((line=Console.ReadLine())!=null) File.AppendAllText(path,line+"\n");
            File.AppendAllText(path,"closed\n");
            return true;
        }
    }
}

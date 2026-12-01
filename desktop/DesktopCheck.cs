using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace Noise.Desktop
{
    // Built only for the disposable host check. It pumps WinForms events without showing a window.
    internal sealed partial class ChatForm
    {
        static void Check(bool success, string step)
        {
            if (!success) throw new Exception("Desktop check failed at " + step);
        }

        internal async Task Exercise(string link)
        {
            Check(wordmark.Image.Width > 80 && Icon != null, "embedded branding");
            Check(AcceptButton == entryActions[EntryMode.Invite] && invite.UseSystemPasswordChar, "fresh welcome screen");
            ShowEntry(EntryMode.Saved,false);
            Check(AcceptButton == entryActions[EntryMode.Saved], "saved membership action");
            await Act(() => OpenMember(""));
            Check(entryStatus.Text == "Select an existing membership file.", "welcome form reports invalid path");
            ShowEntry(EntryMode.Account,false);
            Check(AcceptButton == entryActions[EntryMode.Account] && password.UseSystemPasswordChar && status.Text == "", "account action and reset");
            ShowEntry(EntryMode.Invite,false);
            ApplyTheme("Nord", true);
            Check(welcomeMark.Image == wordmark.Image && entryActions[EntryMode.Invite].BackColor == palette.Accent, "themed welcome brand and primary action");
            Check(feed.BackColor.ToArgb() == ColorTranslator.FromHtml("#2e3440").ToArgb(), "Nord conversation palette");
            appearance.Themes.Add(new CustomTheme { Name = "Fixture", Canvas = "#112233", Accent = "#ffcc66" });
            ApplyTheme("Fixture", true);
            var saved = new JavaScriptSerializer().Deserialize<AppearanceSettings>(File.ReadAllText(SettingsPath));
            Check(saved.Selected == "Fixture" && saved.Themes.Single().Canvas == "#112233", "saved custom appearance");
            ApplyTheme("Dark", true); ApplyTheme("Light", true);
            invite.Text = link;
            display.Text = "Test \"pilot\"";
            await Act(JoinHost);
            Check(selected != null && identity.Text == display.Text && invite.Text.Length == 0, "join");
            string owner = membership;
            using (var returning = new ChatForm(playerPath, profiles)) {
                Check(returning.AcceptButton == returning.entryActions[EntryMode.Saved] &&
                    returning.memberFile.Text == owner && returning.membership == null, "returning welcome awaits Connect");
            }
            string friendLink = await client.CreateInvite(owner, DateTimeOffset.UtcNow.AddHours(1), 1);
            Check(friendLink.Split('#')[0] == link.Split('#')[0], "invite carries the reachable native transport");
            string friend = await client.Join(friendLink, "Synthetic friend");
            await CheckFiles(owner, friend);
            var guest = await client.Call<Member>(friend, "account", new { op = "whoami" });
            Check(guest.display_name == "Synthetic friend", "redeeming the desktop invite");
            var separate = new NativeClient(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"),
                Path.Combine(profiles, "another-device"));
            bool refused = false;
            try { await separate.Join(friendLink, "Second friend"); }
            catch (IOException) { refused = true; }
            Check(refused, "native invite use limit");
            await CheckRoomAndWatch(owner);
            string message = "Synthetic \u00e9 / \u30ce\u30a4\u30ba " + Guid.NewGuid().ToString("N");
            compose.Text = message;
            await Act(SendMessage);
            Check(compose.Text.Length == 0 && feed.Text.Contains(message), "posting Unicode");
            string retryMessage = "Delivery retry " + Guid.NewGuid().ToString("N");
            compose.Text = retryMessage;
            SaveDraft();
            // Simulate a response lost after the host committed the request.
            await client.Send(owner, selected.channel_id, drafts[selected.channel_id].Id, retryMessage);
            await Act(SendMessage);
            Check(page.messages.Count(m => m.body == retryMessage) == 1, "idempotent retry");
            await client.Call<object>(owner, "account", new { op = "create_channel", name = "other", kind = "text", @private = false });
            await Act(RefreshHost);
            compose.Text = "Unsent local draft";
            Channel first = selected;
            var other = channels.Items.Cast<Channel>().Single(c => c.name == "other");
            SelectChannel(other);
            await Act(LoadPage);
            Check(!feed.Text.Contains(message) && compose.Text == "", "changing channels");
            SelectChannel(first);
            await Act(LoadPage);
            Check(feed.Text.Contains(message) && compose.Text == "Unsent local draft", "restoring a channel draft");
            CloseMember();
            await Act(() => OpenMember(owner));
            Check(feed.Text.Contains(message), "reopening the membership and history");

            var pw = Guid.NewGuid().ToString("N");
            await client.Call<object>(owner, "account", new { op = "upgrade", username = "desktopcheck", password = pw });
            CloseMember(); knownFile.Text = owner; username.Text = "desktopcheck"; password.Text = pw;
            await Act(SignInAccount);
            Check(membership != null && membership != owner && password.Text.Length == 0 && feed.Text.Contains(message), "account sign-in");
            var fresh = membership;
            await client.Call<object>(fresh, "account", new { op = "sign_out" });
            await Act(RefreshHost);
            Check(feed.Text.Length == 0 && membership == null, "clearing revoked history");
            CloseMember();

            var json = new JavaScriptSerializer();
            var wrong = json.Deserialize<Dictionary<string, object>>(File.ReadAllText(owner));
            wrong["pin"] = new string('0', 64);
            var wrongPath = Path.Combine(profiles, "wrong-pin.json");
            File.WriteAllText(wrongPath, json.Serialize(wrong), new UTF8Encoding(false));
            await Act(() => OpenMember(wrongPath));
            Check(membership == null && selected == null && feed.Text.Length == 0, "rejecting an incorrect pin");
        }

        async Task CheckRoomAndWatch(string owner)
        {
            await client.Call<object>(owner, "account", new { op = "create_channel", name = "closed", kind = "voice", @private = true });
            await Act(RefreshHost);
            var room = voiceRooms.SelectedItem as Channel;
            Check(room != null && !voiceRooms.Items.Cast<Channel>().Any(r => r.name == "closed") &&
                  people.Items.Count == 0 && roomCount.Text == "Nobody in voice", "authorized empty voice room");
            var path = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "examples", "desktop-presence-fixture.exe");
            var start = new ProcessStartInfo(path, NativeClient.Quote(owner) + " " + room.channel_id) {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true
            };
            using (var fixture = Process.Start(start))
            {
                fixture.BeginErrorReadLine();
                try {
                    var ready = fixture.StandardOutput.ReadLineAsync();
                    Check(await Task.WhenAny(ready, Task.Delay(15000)) == ready && ready.Result == "ready", "synthetic publications");
                    await Act(RefreshHost);
                    Check(roomCount.Text == "1 in voice" && people.Items.Cast<string>().Single() == display.Text &&
                          streams.Items.Count == 3, "live authorized names and streams");
                    await CheckMediaControls();
                    await Act(RefreshHost);
                    var published = streams.Items.Cast<Track>().OrderBy(t => t.track).ToArray();
                    foreach (var t in published) streams.SetItemChecked(streams.Items.IndexOf(t), true);
                    Check(streams.CheckedItems.Count == 2, "two-stream selection limit");
                    await Act(StartWatch);
                    Check(player != null, "viewer launch");
                    string marker = Path.Combine(profiles,"player-check.txt");
                    for (int i = 0; i < 50 && !File.Exists(marker); i++) await Task.Delay(50);
                    string versions = String.Join(",", published.Take(2).Select(t => t.generation));
                    Check(File.Exists(marker) && File.ReadAllText(marker) == room.channel_id + "|21,22|" + versions, "viewer native arguments");
                    using (var child = Process.GetProcessById(player.Id)) {
                        CloseMember();
                        Check(child.WaitForExit(3000) && player == null, "disconnect stops viewer");
                    }
                }
                finally {
                    fixture.StandardInput.Close();
                    if (!fixture.WaitForExit(5000)) { fixture.Kill(); fixture.WaitForExit(); }
                }
            }
            await Act(() => OpenMember(owner));
            Check(people.Items.Count == 0 && streams.Items.Count == 0 && roomCount.Text == "Nobody in voice", "room departure");
        }
    }

    internal static class DesktopCheck
    {
        [STAThread]
        static int Main(string[] args)
        {
            if (MediaCheck.Run(args)) return 0;
            if (args.Length == 6 && args[0] == "watch" && args[4] == "--generations") {
                // Stand in for a video window on the machine running this nonvisual check.
                File.WriteAllText(Path.Combine(Path.GetDirectoryName(args[1]), "player-check.txt"), args[2] + "|" + args[3] + "|" + args[5]);
                System.Threading.Thread.Sleep(30000);
                return 0;
            }
            if (args.Length != 1) return 2;
            string link = Console.In.ReadToEnd().Trim();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            int code = 1;
            using (var form = new ChatForm(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "noise-probe.exe"), args[0], Application.ExecutablePath))
            {
                var handle = form.Handle;
                form.BeginInvoke(new Action(async () => {
                    try {
                        await form.Exercise(link);
                        Console.WriteLine("Passed hidden Windows Forms check: brand, themes, invites, private room filtering, live presence, media helper launch and stop, push-to-talk, receive-only audio, file and image transfer, Unicode chat, retry, drafts, sign-in, revocation, pin mismatch.");
                        code = 0;
                    }
                    catch (Exception e) {
                        Console.Error.WriteLine(e.Message.StartsWith("Desktop check failed at ") ? e.Message : "Desktop check failed while exercising the client.");
                    }
                    finally { Application.ExitThread(); }
                }));
                Application.Run();
            }
            return code;
        }
    }
}

using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Linq;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        readonly Button serverButton = ButtonFor("Servers");
        sealed class ServerEntry
        {
            public string Pin, Path, Address, Alias;
            public string Name { get { return String.IsNullOrWhiteSpace(Alias) ? Address : Alias; } }
        }
        string CatalogPath { get { return Path.Combine(profiles,"servers.json"); } }
        static readonly JavaScriptSerializer serverJson = new JavaScriptSerializer();
        static ServerEntry DescribeServer(string path)
        {
            if (String.IsNullOrWhiteSpace(path)) return null;
            try {
                var f = new FileInfo(path);
                if (!f.Exists || f.Length > 4096) return null;
                var row = serverJson.Deserialize<Dictionary<string,object>>(File.ReadAllText(f.FullName));
                if (row == null || !row.ContainsKey("pin") || !row.ContainsKey("address") || !row.ContainsKey("session")) return null;
                string pin = row["pin"] as string, address = row["address"] as string, session = row["session"] as string;
                if (pin == null || pin.Length != 64 || !pin.All(Uri.IsHexDigit) || String.IsNullOrEmpty(session) ||
                    String.IsNullOrWhiteSpace(address) || address.Length > 260 || address.Any(Char.IsControl)) return null;
                return new ServerEntry { Pin=pin.ToLowerInvariant(), Address=address, Path=f.FullName };
            } catch (IOException) {} catch (UnauthorizedAccessException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
            return null;
        }
        Dictionary<string,ServerEntry> KnownServers()
        {
            var servers = new Dictionary<string,ServerEntry>(StringComparer.OrdinalIgnoreCase);
            if (!Directory.Exists(profiles)) return servers;
            try {
                if (File.Exists(CatalogPath) && new FileInfo(CatalogPath).Length <= 1024*1024) {
                    var records = serverJson.Deserialize<List<ServerEntry>>(File.ReadAllText(CatalogPath));
                    foreach (var item in records ?? new List<ServerEntry>()) {
                        var saved = item == null ? null : DescribeServer(item.Path);
                        if (saved == null || saved.Pin != item.Pin) continue;
                        saved.Alias = item.Alias; servers[saved.Pin] = saved;
                    }
                }
            } catch (IOException) {} catch (UnauthorizedAccessException) {} catch (ArgumentException) {} catch (InvalidOperationException) {}
            foreach (var path in Directory.GetFiles(profiles,"*.json").OrderByDescending(File.GetLastWriteTimeUtc)) {
                if (String.Equals(path,CatalogPath,StringComparison.OrdinalIgnoreCase)) continue;
                var saved = DescribeServer(path);
                if (saved != null && !servers.ContainsKey(saved.Pin)) servers.Add(saved.Pin,saved);
            }
            return servers;
        }
        static void SaveLocalJson(string path, object value)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(path));
            string temp = path+"."+Guid.NewGuid().ToString("N")+".tmp";
            try {
                File.WriteAllText(temp,serverJson.Serialize(value));
                if (File.Exists(path)) File.Replace(temp,path,null);
                else File.Move(temp,path);
            } finally { if (File.Exists(temp)) File.Delete(temp); }
        }
        void RememberServer(ServerEntry active, string newName)
        {
            var servers = KnownServers();
            ServerEntry prior;
            if (servers.TryGetValue(active.Pin,out prior)) active.Alias = prior.Alias;
            if (newName != null) active.Alias = newName.Trim();
            servers[active.Pin] = active;
            // Catalogue only paths and public host metadata. Membership files retain the tokens.
            SaveLocalJson(CatalogPath,servers.Values.Select(s=>new {s.Pin,s.Path,s.Address,s.Alias}).ToArray());
        }
        void UpdateServerButton()
        {
            var active = DescribeServer(membership);
            if (active != null) {
                try { RememberServer(active,null); }
                catch (IOException) {} catch (UnauthorizedAccessException) {}
            }
            serverButton.Text = active == null ? "Servers" : active.Name.Replace("&","&&")+"  ▾";
            serverButton.AccessibleName = active == null ? "Servers" : "Switch server, current server "+active.Name;
        }
        bool CanLeaveServer()
        {
            if (membership == null) return true;
            bool pending = !String.IsNullOrEmpty(compose.Text) || drafts.Any(d=>!String.IsNullOrEmpty(d.Value.Body)) ||
                stagedFiles.Any(d=>d.Value.Count!=0);
            return !pending || MessageBox.Show(this,"Switching servers will discard your unsent drafts on this server. Switch anyway?",
                "Switch server",MessageBoxButtons.YesNo,MessageBoxIcon.Question) == DialogResult.Yes;
        }
        async Task SwitchServer(ServerEntry target)
        {
            // A disconnected destination must leave the current workspace and call usable.
            await client.Call<Member>(target.Path,"account",new { op="whoami" });
            if (membership != null) CloseMember();
            await OpenMember(target.Path);
        }
        void ShowServers()
        {
            if (busy) return;
            var active = DescribeServer(membership);
            var menu = new ContextMenuStrip();
            menu.Closed += (s,e) => BeginInvoke(new Action(menu.Dispose));
            foreach (var item in KnownServers().Values.OrderBy(v=>v.Name,StringComparer.CurrentCultureIgnoreCase)) {
                var target = item;
                bool current = active != null && active.Pin == item.Pin;
                var choice = new ToolStripMenuItem(item.Name.Replace("&","&&")) { Checked=current, ToolTipText=item.Address };
                choice.Click += async (s,e) => {
                    if (current || busy || !CanLeaveServer()) return;
                    await Act(async () => {
                        try { await SwitchServer(target); }
                        catch (IOException ex) { MessageBox.Show(this,ex.Message,"Switch server"); }
                    });
                };
                menu.Items.Add(choice);
            }
            if (menu.Items.Count > 0) menu.Items.Add(new ToolStripSeparator());
            if (active != null) menu.Items.Add("Rename server on this device…",null,(s,e)=>RenameServer(active));
            menu.Items.Add("Join another server…",null,(s,e)=>{
                if (busy || !CanLeaveServer()) return;
                if (membership != null) CloseMember();
                ShowEntry(EntryMode.Invite,true);
            });
            menu.Items.Add("Host a server…",null,(s,e)=>ShowLocalHost());
            menu.Show(serverButton,0,serverButton.Height);
        }
        void RenameServer(ServerEntry active)
        {
            using (var dialog = new Form { Text="Server name", Font=Font, StartPosition=FormStartPosition.CenterParent,
                FormBorderStyle=FormBorderStyle.FixedDialog, MaximizeBox=false, MinimizeBox=false, ClientSize=new Size(340,132) }) {
                var grid=Stack(); grid.Padding=new Padding(16);
                var input=new TextBox { Text=active.Alias ?? active.Address, MaxLength=48, Dock=DockStyle.Top, AccessibleName="Server name on this device" };
                Append(grid,LabelFor("Server name on this device")); Append(grid,input);
                var save=ButtonFor("Save"); save.DialogResult=DialogResult.OK; Append(grid,save);
                dialog.Controls.Add(grid); dialog.AcceptButton=save; PaintControls(dialog,palette.Canvas);
                if (dialog.ShowDialog(this)!=DialogResult.OK) return;
                try { RememberServer(active,input.Text); UpdateServerButton(); }
                catch (IOException ex) { MessageBox.Show(this,ex.Message,"Server name"); }
                catch (UnauthorizedAccessException) { MessageBox.Show(this,"Windows denied access to the server list.","Server name"); }
            }
        }
    }
}

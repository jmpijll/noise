using System;
using System.Linq;
using System.Windows.Forms;

namespace Noise.Desktop
{
    internal sealed partial class ChatForm
    {
        sealed partial class SettingsView
        {
            sealed class ListedInvite
            {
                public long invite_id, expires_at, uses;
                public long? max_uses;
                public bool revoked;
                public override string ToString()
                {
                    string end=expires_at>253402300799L ? "after 9999" :
                        DateTimeOffset.FromUnixTimeSeconds(expires_at).LocalDateTime.ToString("g");
                    return String.Format("#{0} · {1}/{2} uses · expires {3}", invite_id, uses,
                        max_uses.HasValue ? max_uses.Value.ToString() : "∞",
                        end);
                }
            }
            sealed class InviteList { public ListedInvite[] invites; }
            async void InviteModeration()
            {
                var choice=Choice("Active invite");
                Field("Active invite",choice);
                choice.Enabled=false;
                try {
                    var list=await app.client.Call<InviteList>(app.membership,"account",new {op="list_invites"});
                    if(choice.IsDisposed || active!="Invites")return;
                    long now=DateTimeOffset.UtcNow.ToUnixTimeSeconds();
                    var available=list.invites.Where(i=>!i.revoked && i.expires_at>now && (!i.max_uses.HasValue || i.uses<i.max_uses.Value))
                        .OrderByDescending(i=>i.invite_id).ToArray();
                    if(available.Length==0){choice.Items.Add("No active invites.");choice.SelectedIndex=0;return;}
                    choice.Items.AddRange(available);choice.SelectedIndex=0;choice.Enabled=true;
                    var revoke=ActionButton("Revoke invite",false);revoke.Tag="danger";
                    revoke.Click+=async(s,e)=>{
                        var invite=(ListedInvite)choice.SelectedItem;
                        if(saving || MessageBox.Show(this,"Anyone holding this invite will need a new one.",
                            "Revoke invite #"+invite.invite_id+"?",MessageBoxButtons.OKCancel,MessageBoxIcon.Question)!=DialogResult.OK)return;
                        saving=true;page.Enabled=rail.Enabled=false;
                        try {
                            await app.client.Call<object>(app.membership,"account",new {op="revoke_invite",invite_id=invite.invite_id});
                            ShowPage("Invites");feedback.Text="Invite revoked.";
                        }catch(Exception ex){if(!IsDisposed)feedback.Text=ex.Message;}
                        finally{saving=false;if(!IsDisposed){page.Enabled=rail.Enabled=true;}}
                    };
                    app.PaintControls(this,app.palette.Canvas);
                } catch(Exception ex){if(!choice.IsDisposed)feedback.Text=ex.Message;}
            }
        }
    }
}

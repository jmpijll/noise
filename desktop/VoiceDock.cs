using System;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace Noise.Desktop
{
    // Short, optional movement. The Windows "Animation effects" setting turns all of it off,
    // and so does a remote session, where layered fades cost more than they explain.
    internal static class Motion
    {
        [DllImport("user32.dll")] static extern bool SystemParametersInfo(int action,int param,ref int value,int flags);
        internal static bool? Forced;
        public static bool Enabled { get {
            if(Forced.HasValue)return Forced.Value;
            int on=1; const int SPI_GETCLIENTAREAANIMATION=0x1042;
            if(!SystemParametersInfo(SPI_GETCLIENTAREAANIMATION,0,ref on,0))on=1;
            return on!=0 && !SystemInformation.TerminalServerSession;
        } }
        // Fades a popover in while it settles the last few pixels into place.
        public static void Reveal(Form surface,int rise=6,int milliseconds=120)
        {
            if(surface.IsDisposed)return;
            if(!Enabled){surface.Opacity=1;return;}
            var home=surface.Location; var clock=Stopwatch.StartNew();
            var timer=new Timer {Interval=15};
            surface.Opacity=0; surface.Location=new Point(home.X,home.Y+rise);
            timer.Tick+=(s,e)=>{
                if(surface.IsDisposed || !surface.Visible){timer.Dispose();return;}
                double t=Math.Min(1,clock.ElapsedMilliseconds/(double)milliseconds), eased=1-Math.Pow(1-t,3);
                surface.Location=new Point(home.X,home.Y+(int)Math.Round((1-eased)*rise));
                surface.Opacity=eased;
                if(t>=1)timer.Dispose();
            };
            timer.Start();
        }
    }

    internal sealed partial class ChatForm
    {
        sealed class VoiceIconButton : Button
        {
            readonly string icon;
            public bool Active, Slashed, DangerState;
            readonly Timer fade=new Timer {Interval=15};
            double heat;
            bool hot, pressed;
            public VoiceIconButton(string icon)
            {
                this.icon=icon; AutoSize=false; Size=Dpi.Sz(34,30);
                FlatStyle=FlatStyle.Flat; FlatAppearance.BorderSize=0; Margin=Dpi.Pad(0,0,5,0);
                Cursor=Cursors.Hand;
                SetStyle(ControlStyles.UserPaint|ControlStyles.AllPaintingInWmPaint|ControlStyles.OptimizedDoubleBuffer,true);
                fade.Tick+=(s,e)=>{
                    double goal=Lit ? 1 : 0;
                    heat+=Math.Sign(goal-heat)*Math.Min(.25,Math.Abs(goal-heat));
                    if(Math.Abs(goal-heat)<.01){heat=goal;fade.Stop();}
                    Invalidate();
                };
            }
            bool Lit { get { return Enabled && (hot || (Focused && ShowFocusCues)); } }
            public void Aim()
            {
                if(!Motion.Enabled || !IsHandleCreated || !Visible){heat=Lit ? 1 : 0;fade.Stop();Invalidate();}
                else if(!fade.Enabled)fade.Start();
            }
            protected override void OnMouseEnter(EventArgs e){base.OnMouseEnter(e);hot=true;Aim();}
            protected override void OnMouseLeave(EventArgs e){base.OnMouseLeave(e);hot=pressed=false;Aim();}
            protected override void OnMouseDown(MouseEventArgs e){base.OnMouseDown(e);pressed=e.Button==MouseButtons.Left;Invalidate();}
            protected override void OnMouseUp(MouseEventArgs e){base.OnMouseUp(e);pressed=false;Invalidate();}
            protected override void OnGotFocus(EventArgs e){base.OnGotFocus(e);Aim();}
            protected override void OnLostFocus(EventArgs e){base.OnLostFocus(e);Aim();}
            protected override void OnEnabledChanged(EventArgs e){base.OnEnabledChanged(e);Aim();}
            protected override void Dispose(bool disposing){if(disposing)fade.Dispose();base.Dispose(disposing);}
            protected override void OnPaint(PaintEventArgs e)
            {
                var app=FindForm() as ChatForm;
                if(app==null || app.palette==null || Width<12 || Height<12){base.OnPaint(e);return;}
                var theme=app.palette;var g=e.Graphics;
                var outside=Parent==null ? theme.Dock : Parent.BackColor;
                g.Clear(outside); g.SmoothingMode=SmoothingMode.AntiAlias;
                Color fill, border, ink;
                if(!Enabled) {
                    fill=theme.Control; border=theme.Hairline; ink=theme.TextDim;
                } else if(DangerState || icon=="leave") {
                    double baseTint=icon=="leave" ? .09 : .14;
                    double hoverTint=icon=="leave" ? .20 : .22;
                    fill=Palette.Mix(outside,theme.Danger,baseTint+(hoverTint-baseTint)*heat);
                    border=Palette.Mix(outside,theme.Danger,icon=="leave" ? (.22+.16*heat) : .36);
                    ink=theme.Danger;
                } else if(Active) {
                    fill=Palette.Mix(outside,theme.Accent,.13+.06*heat);
                    border=Palette.Mix(outside,theme.Accent,.35);
                    ink=theme.Accent;
                } else {
                    fill=Palette.Mix(theme.Control,theme.ControlHover,heat);
                    border=Palette.Mix(theme.Hairline,theme.Line,heat);
                    ink=Palette.Mix(Palette.Mix(theme.TextSecondary,theme.Text,.35),theme.Text,heat);
                }
                if(pressed && hot && Enabled)fill=Palette.Mix(fill,Color.Black,.15);
                var rect=new Rectangle(0,0,Width-1,Height-1);
                using(var path=Rounded(rect,Dpi.S(10)))
                using(var brush=new SolidBrush(fill))
                using(var pen=new Pen(border)) {
                    g.FillPath(brush,path); g.DrawPath(pen,path);
                    if(Focused && ShowFocusCues)using(var ring=new Pen(theme.Link,Dpi.Sf(1.5f)))g.DrawPath(ring,path);
                }
                int sz=Dpi.S(icon=="leave" ? 14 : 15);
                var box=new Rectangle((Width-sz)/2,(Height-sz)/2,sz,sz);
                if(icon=="music") {
                    using(var pen=new Pen(ink,Dpi.Sf(1.65f)) { StartCap=LineCap.Round, EndCap=LineCap.Round, LineJoin=LineJoin.Round })
                    using(var brush=new SolidBrush(ink)) {
                        float x=box.X, y=box.Y, w=box.Width, h=box.Height;
                        g.DrawLine(pen, x+w*0.38f, y+h*0.76f, x+w*0.38f, y+h*0.20f);
                        g.DrawLine(pen, x+w*0.84f, y+h*0.68f, x+w*0.84f, y+h*0.14f);
                        g.DrawLine(pen, x+w*0.38f, y+h*0.20f, x+w*0.84f, y+h*0.14f);
                        g.FillEllipse(brush, x+w*0.14f, y+h*0.64f, w*0.28f, h*0.24f);
                        g.FillEllipse(brush, x+w*0.60f, y+h*0.56f, w*0.28f, h*0.24f);
                    }
                    return;
                }
                string glyph=icon=="mic" ? (Slashed ? "mic-off" : "mic")
                    : icon=="headset" ? (Slashed ? "headset-off" : "headset")
                    : icon=="share" ? "share"
                    : icon=="leave" ? "leave"
                    : "sliders";
                StudioIcons.Draw(g,glyph,box,ink,Dpi.Sf(1.7f));
            }
        }

        sealed class VoiceDockRoomButton : Button
        {
            public string StatusText = "Connected", ServerName = "";
            public bool StatusLive = true;
            bool hot;
            public VoiceDockRoomButton()
            {
                AutoSize=false; Height=Dpi.S(36); FlatStyle=FlatStyle.Flat; FlatAppearance.BorderSize=0;
                Margin=Padding.Empty; Cursor=Cursors.Hand;
                SetStyle(ControlStyles.UserPaint|ControlStyles.AllPaintingInWmPaint|ControlStyles.OptimizedDoubleBuffer,true);
            }
            protected override void OnMouseEnter(EventArgs e){base.OnMouseEnter(e);hot=true;Invalidate();}
            protected override void OnMouseLeave(EventArgs e){base.OnMouseLeave(e);hot=false;Invalidate();}
            protected override void OnPaint(PaintEventArgs e)
            {
                var app=FindForm() as ChatForm;
                if(app==null || app.palette==null || Width<20 || Height<16){base.OnPaint(e);return;}
                var p=app.palette; var g=e.Graphics;
                var bg=Parent==null ? p.Dock : Parent.BackColor;
                g.Clear(bg); g.SmoothingMode=SmoothingMode.AntiAlias;
                if(hot && Enabled) {
                    using(var path=Rounded(new Rectangle(0,0,Width-1,Height-1),Dpi.S(10)))
                    using(var fill=new SolidBrush(Palette.Mix(bg,p.Text,.05))) g.FillPath(fill,path);
                }
                int sig=Dpi.S(14);
                StudioIcons.Draw(g,"signal",new Rectangle(Dpi.S(4),(Height-sig)/2,sig,sig),StatusLive ? p.Voice : p.Muted,Dpi.Sf(1.6f));
                int x=Dpi.S(24), w=Math.Max(1,Width-x-Dpi.S(4));
                var flags=TextFormatFlags.NoPadding|TextFormatFlags.NoPrefix|TextFormatFlags.SingleLine|TextFormatFlags.EndEllipsis;
                int topH=Dpi.S(17), subY=Dpi.S(19), subH=Math.Max(1,Height-subY);
                TextRenderer.DrawText(g,Text,app.fontCompactBold,new Rectangle(x,Dpi.S(2),w,topH),p.Text,flags);
                int statusW=TextRenderer.MeasureText(g,StatusText,app.fontMicro,new Size(w,subH),flags).Width;
                TextRenderer.DrawText(g,StatusText,app.fontMicro,new Rectangle(x,subY,Math.Min(w,statusW+Dpi.S(2)),subH),StatusLive ? p.Voice : p.Muted,flags);
                if(!String.IsNullOrEmpty(ServerName) && statusW+Dpi.S(8)<w) {
                    TextRenderer.DrawText(g," · "+ServerName,app.fontMicro,new Rectangle(x+statusW,subY,Math.Max(1,w-statusW),subH),p.Muted,flags);
                }
                if(Focused && ShowFocusCues)ControlPaint.DrawFocusRectangle(g,Rectangle.Inflate(ClientRectangle,-2,-2),p.Text,bg);
            }
        }

        // A borderless popover with Windows 11 DWM anti-aliased rounding, border and shadow.
        sealed class PopoverForm : Form
        {
            readonly ChatForm app;
            bool dwmSurface;
            public PopoverForm(ChatForm app)
            {
                this.app=app; AutoScaleMode=AutoScaleMode.None;
                FormBorderStyle=FormBorderStyle.None; StartPosition=FormStartPosition.Manual;
                ShowInTaskbar=false; AutoSize=true; AutoSizeMode=AutoSizeMode.GrowAndShrink;
                Padding=Dpi.Pad(14,10,14,14); KeyPreview=true; Tag="popover";
                SetStyle(ControlStyles.ResizeRedraw|ControlStyles.OptimizedDoubleBuffer,true);
            }
            protected override void OnHandleCreated(EventArgs e)
            {
                base.OnHandleCreated(e);
                dwmSurface = ApplyDwmSurface(this, app.palette, false);
                if (!dwmSurface) RoundSurface(this, Dpi.S(10));
            }
            protected override CreateParams CreateParams { get {
                var p=base.CreateParams; p.ClassStyle|=0x20000; return p; // CS_DROPSHADOW
            } }
            protected override void OnKeyDown(KeyEventArgs e)
            {
                if (e.KeyCode == Keys.Escape) { e.Handled = true; Close(); return; }
                base.OnKeyDown(e);
            }
            protected override void OnPaint(PaintEventArgs e)
            {
                base.OnPaint(e);
                if(dwmSurface || Width<22 || Height<22 || app.palette==null)return;
                e.Graphics.SmoothingMode=SmoothingMode.AntiAlias;
                using(var path=Rounded(new Rectangle(0,0,Width-1,Height-1),Dpi.S(20)))
                using(var pen=new Pen(app.palette.Line))e.Graphics.DrawPath(pen,path);
            }
        }

        enum MeterState { Idle, Opening, Live, Quiet, Loud, Failed }

        // The level bar never opens a device. It only draws what a microphone test reports.
        sealed class LevelMeter : Control
        {
            sealed class Access : ControlAccessibleObject
            {
                readonly LevelMeter meter;
                public Access(LevelMeter meter):base(meter){this.meter=meter;}
                public override AccessibleRole Role { get { return AccessibleRole.ProgressBar; } }
                public override string Value { get { return meter.Percent+"%"; } set {} }
                public override AccessibleStates State { get { return base.State|AccessibleStates.ReadOnly; } }
            }
            readonly ChatForm app;
            readonly Timer glide=new Timer {Interval=30};
            double goal, shown, held;
            int heldAt;
            public MeterState State { get; private set; }
            public int Percent { get { return (int)Math.Round(goal*100); } }
            public LevelMeter(ChatForm app)
            {
                this.app=app; Height=Dpi.S(14); Dock=DockStyle.Top; Margin=Dpi.Pad(0,8,0,0); TabStop=false;
                AccessibleName="Microphone level";
                SetStyle(ControlStyles.UserPaint|ControlStyles.AllPaintingInWmPaint|ControlStyles.OptimizedDoubleBuffer|ControlStyles.ResizeRedraw,true);
                SetStyle(ControlStyles.Selectable,false);
                glide.Tick+=(s,e)=>{
                    shown+=(goal-shown)*(goal>shown ? .6 : .24);
                    if(goal>=held){held=goal;heldAt=Environment.TickCount;}
                    else if(unchecked((uint)(Environment.TickCount-heldAt))>600)held=Math.Max(goal,held-.05);
                    if(goal==0 && shown<.005 && held<.005){shown=held=0;glide.Stop();}
                    Invalidate();
                };
            }
            protected override AccessibleObject CreateAccessibilityInstance(){return new Access(this);}
            // amplitude: 0–100 percent of full scale after gain, drawn on a 42 dB scale so speech is readable.
            public void Display(MeterState state,double amplitude)
            {
                State=state;
                bool live=state==MeterState.Live || state==MeterState.Quiet || state==MeterState.Loud;
                goal=!live || amplitude<=0 ? 0 : Math.Max(0,Math.Min(1,(20*Math.Log10(amplitude/100)+42)/42));
                if(!Motion.Enabled || !IsHandleCreated){shown=held=goal;glide.Stop();}
                else if(!glide.Enabled)glide.Start();
                Invalidate();
            }
            protected override void Dispose(bool disposing){if(disposing)glide.Dispose();base.Dispose(disposing);}
            protected override void OnPaint(PaintEventArgs e)
            {
                var g=e.Graphics; var theme=app.palette;
                bool contrast=SystemInformation.HighContrast || theme==null;
                var back=Parent==null ? BackColor : Parent.BackColor;
                g.Clear(back);
                if(Width<12)return;
                g.SmoothingMode=SmoothingMode.AntiAlias;
                int thick=Dpi.S(6); int y=(Height-thick)/2;
                var track=new Rectangle(0,y,Width-1,thick);
                Color danger=contrast ? SystemColors.Highlight : theme.Danger;
                Color ink=contrast ? SystemColors.Highlight : theme.Voice;
                using(var path=Rounded(track,thick))
                using(var fill=new SolidBrush(contrast ? SystemColors.GrayText : State==MeterState.Failed ? Palette.Mix(back,danger,.45) : theme.Line))
                    g.FillPath(fill,path);
                int width=(int)Math.Round((Width-1)*shown);
                if(width>=thick)
                    using(var path=Rounded(new Rectangle(0,y,width,thick),thick))
                    using(var fill=new SolidBrush(State==MeterState.Loud ? danger : ink))g.FillPath(fill,path);
                if(held>.03 && held-shown>.02)
                    using(var mark=new SolidBrush(contrast ? SystemColors.ControlText : theme.Muted))
                        g.FillRectangle(mark,(int)Math.Round((Width-Dpi.S(3))*held),y-Dpi.S(2),Dpi.S(2),thick+Dpi.S(4));
            }
        }
        // Screen readers hear a status when it changes, not only when they visit it.
        sealed class LiveLabel : Label
        {
            public void Say(string text)
            {
                if(Text==text)return;
                Text=text;
                if(IsHandleCreated)AccessibilityNotifyClients(AccessibleEvents.NameChange,-1);
            }
        }

        // Device, transmit, gain, echo and test in one column. The popover and the Settings
        // page both host View. Nothing here waits for a confirmation: gain and transmit apply
        // immediately, device and echo changes after a short pause so stepping through a list
        // with the keyboard does not restart audio for every item.
        sealed class VoiceFields
        {
            public const int Column=252;
            public readonly TableLayoutPanel View=Stack();
            public int QuietAfter=1800;
            readonly ChatForm app;
            readonly ComboBox input=Choice("Microphone"), playback=Choice("Audio output"), transmit=Choice("Transmit");
            readonly bool full;
            readonly ThemedCheck echo=new ThemedCheck {Text="Echo cancellation",AutoSize=true,Margin=Dpi.Pad(0,8,0,0)};
            readonly GainSlider gain=new GainSlider {Minimum=0,Maximum=200,SmallChange=5,LargeChange=10,AccessibleName="Microphone gain"};
            readonly Label gainText;
            readonly LiveLabel note=new LiveLabel {AutoSize=false,Dock=DockStyle.Top,UseMnemonic=false,Tag="muted",
                Margin=Dpi.Pad(0,3,0,0),AccessibleName="Microphone test status"};
            readonly Button test=ButtonFor("Test microphone");
            readonly Timer settle=new Timer {Interval=250};
            readonly EventHandler voiceChanged;
            MediaWorker preview;
            bool filling, noteDanger, wantPush, wantEcho;
            // What the controls last asked for. Closing reads these, not the disposed controls.
            string wantInput, wantOutput;
            bool holdsLocalMute;
            int lastPeak, heardAt, loudAt;
            public LevelMeter Meter { get; private set; }
            public bool Testing { get { return preview!=null; } }
            public string Status { get { return note.Text; } }
            public bool DroppedDown { get { return input.DroppedDown || playback.DroppedDown || transmit.DroppedDown; } }

            public VoiceFields(ChatForm app,AudioDevice[] devices,bool full=false)
            {
                this.app=app;this.full=full; Meter=new LevelMeter(app);
                transmit.Items.AddRange(new object[]{"Open mic","Push to talk"});
                gain.Colors=app.palette; gain.Value=Math.Max(0,Math.Min(200,app.microphoneGain));
                gainText=app.WorkspaceLabel("",false);
                gainText.Margin=Dpi.Pad(0,8,0,4);
                if(full) {
                    var pair=new BufferedTablePanel {ColumnCount=2,RowCount=1,AutoSize=true,Dock=DockStyle.Top,Margin=Padding.Empty};
                    pair.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,55));
                    pair.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,45));
                    var left=Stack();var right=Stack();
                    left.Margin=Dpi.Pad(0,0,6,0);right.Margin=Dpi.Pad(6,0,0,0);
                    Field(left,"Microphone",input);Field(right,"Transmit",transmit);
                    pair.Controls.Add(left,0,0);pair.Controls.Add(right,1,0);Append(View,pair);
                } else {
                    Field(View,"Microphone",input);Field(View,"Audio output",playback);Field(View,"Transmit",transmit);
                }
                Append(View,gainText);Append(View,gain);Append(View,echo);
                if(full) {
                    var noiseSupp=new ThemedCheck {Text="Noise suppression & limiter",AutoSize=true,Checked=app.voicePrefs.NoiseSuppression,Margin=Dpi.Pad(0,4,0,0)};
                    noiseSupp.CheckedChanged+=(s,e)=>{
                        if(filling)return;
                        app.voicePrefs.NoiseSuppression=noiseSupp.Checked;
                        app.ApplyVoiceDsp();
                        app.QueueVoiceSave();
                    };
                    Append(View,noiseSupp);
                    var gateLabel=app.WorkspaceLabel("Noise gate · "+app.voicePrefs.NoiseGateDb+" dB",false);
                    gateLabel.Margin=Dpi.Pad(0,8,0,2);
                    var gateSlider=new GainSlider {AccessibleName="Noise gate",Colors=app.palette,Minimum=10,Maximum=80,Value=Math.Max(10,Math.Min(80,-app.voicePrefs.NoiseGateDb)),LargeChange=6,SmallChange=2,Dock=DockStyle.Top};
                    gateSlider.ValueChanged+=(s,e)=>{
                        app.voicePrefs.NoiseGateDb=-gateSlider.Value;
                        gateLabel.Text="Noise gate · "+app.voicePrefs.NoiseGateDb+" dB";
                        app.ApplyVoiceDsp();
                        app.QueueVoiceSave();
                    };
                    Append(View,gateLabel); Append(View,gateSlider);
                    var pttChoices=new[] { "Right Ctrl", "Mouse 4 (Side)", "V", "Right Alt", "Caps Lock" };
                    var pttKeys=new[] { (int)Keys.RControlKey, (int)Keys.XButton1, (int)Keys.V, (int)Keys.RMenu, (int)Keys.CapsLock };
                    int pttIdx=Array.IndexOf(pttKeys, app.voicePrefs.PttKey);
                    if(pttIdx<0) pttIdx=0;
                    app.PreferenceChoice(View,"Global Push-to-Talk key",pttChoices,pttIdx,i=>app.voicePrefs.PttKey=pttKeys[i]);
                }
                var testRow=new BufferedTablePanel {ColumnCount=2,RowCount=1,AutoSize=true,Dock=DockStyle.Top,Margin=Dpi.Pad(0,8,0,0)};
                testRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
                testRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
                test.Margin=Padding.Empty;Meter.Dock=DockStyle.Fill;Meter.Margin=Dpi.Pad(10,0,0,0);
                testRow.Controls.Add(test,0,0);testRow.Controls.Add(Meter,1,0);Append(View,testRow);
                note.Height=app.Font.Height*(full?1:2)+Dpi.S(4);Append(View,note);
                if(full)app.PreferenceChoice(View,"When joining voice",JoinOptions,app.voicePrefs.Join,i=>app.voicePrefs.Join=i);
                Fill(devices ?? new AudioDevice[0]);

                foreach(var choice in new[]{input,playback,transmit}) {
                    var box=choice;
                    // While a list is open the highlighted row is only being browsed.
                    box.SelectedIndexChanged+=(s,e)=>{ if(!filling && !box.DroppedDown)Changed(); };
                    box.DropDownClosed+=(s,e)=>{
                        if(box.IsHandleCreated && !box.IsDisposed)box.BeginInvoke(new Action(()=>{ if(!View.IsDisposed)Changed(); }));
                    };
                }
                echo.CheckedChanged+=(s,e)=>{ if(!filling)Changed(); };
                gain.ValueChanged+=(s,e)=>{
                    ShowGain(); gain.Invalidate();
                    if(filling)return;
                    app.SetMicrophoneGain(gain.Value);
                    if(preview!=null && Meter.State!=MeterState.Opening)Draw();
                };
                test.Click+=(s,e)=>{ if(preview!=null)StopTest(Idle());else StartTest(); };
                settle.Tick+=(s,e)=>Flush();
                voiceChanged=(s,e)=>{ if(!View.IsDisposed)Refresh(); };
                app.VoiceChanged+=voiceChanged;
                View.Disposed+=(s,e)=>{
                    app.VoiceChanged-=voiceChanged;
                    bool pending=settle.Enabled; settle.Dispose();
                    if(pending && !app.IsDisposed)Apply();
                    if(preview!=null){preview.Dispose();preview=null;}
                    if(full)playback.Dispose();
                    SetLocalMute(false);
                };
                ShowGain(); Refresh(); Say(Idle(),false);
                if(devices==null)LoadDevices();
            }
            void Field(TableLayoutPanel parent,string name,Control c){var label=app.WorkspaceLabel(name,false);label.Margin=Dpi.Pad(0,8,0,4);Append(parent,label);c.Dock=DockStyle.Top;c.Margin=Padding.Empty;Append(parent,c);}
            public void FocusFirst(){ if(input.CanFocus)input.Focus(); }
            async void LoadDevices()
            {
                try {
                    var found=await app.client.AudioDevices();
                    // Leave the lists alone if the user is already working in them.
                    if(View.IsDisposed || DroppedDown || settle.Enabled)return;
                    Fill(found ?? new AudioDevice[0]);
                }
                catch(Exception) { if(!View.IsDisposed && preview==null)Say("Could not list audio devices. System default still works.",false); }
            }
            void Fill(AudioDevice[] devices)
            {
                filling=true;
                try {
                    input.Items.Clear();playback.Items.Clear();
                    if(!full)input.Items.Add("Listen only");input.Items.Add("System default");playback.Items.Add("System default");
                    foreach(var device in devices)(device.direction=="Microphone" ? input : playback).Items.Add(device);
                    input.SelectedIndex=Select(input,app.inputDevice,full || app.inputDevice==null ? 0 : 1,"Microphone");
                    playback.SelectedIndex=Select(playback,app.outputDevice,0,"Output");
                    transmit.SelectedIndex=app.pushToTalk ? 1 : 0;
                    echo.Checked=app.echoCancellation;
                }
                finally { filling=false; }
                Want(); Refresh();
            }
            void Want(){wantInput=InputId;wantOutput=full?app.outputDevice:Id(playback);wantPush=transmit.SelectedIndex==1;wantEcho=echo.Checked;}
            // A saved device that is unplugged stays selected and named as missing instead of
            // being swapped for another one without the user noticing.
            static int Select(ComboBox box,string id,int fallback,string kind)
            {
                if(id==null || id=="default")return fallback;
                foreach(var device in box.Items.OfType<AudioDevice>())if(device.id==id)return box.Items.IndexOf(device);
                return box.Items.Add(new AudioDevice {id=id,name="Saved "+kind.ToLowerInvariant()+" (not connected)",direction=kind});
            }
            static string Id(ComboBox box){var device=box.SelectedItem as AudioDevice;return device==null ? "default" : device.id;}
            string InputId { get { return !full && input.SelectedIndex==0 ? null : Id(input); } }
            void ShowGain(){gainText.Text="Microphone gain · "+gain.Value+"%";}
            string Idle(){return !full && input.SelectedIndex<=0 ? "Choose a microphone to test it." : app.voiceConnected && app.microphone==null ? "Test to see your level. Your mic is off in the room." : "Test to see your level. Nothing is sent to the room.";}
            void Say(string text,bool danger)
            {
                noteDanger=danger; note.Say(text);
                if(app.palette!=null)note.ForeColor=danger ? app.palette.Danger : app.palette.Muted;
            }
            void Refresh()
            {
                bool mic=full || input.SelectedIndex>0;
                transmit.Enabled=echo.Enabled=gain.Enabled=test.Enabled=mic;
                gain.Invalidate();
                if(app.palette!=null)note.ForeColor=noteDanger ? app.palette.Danger : app.palette.Muted;
                if(preview==null && !noteDanger && (note.Text.StartsWith("Test to see") || note.Text.StartsWith("Choose a microphone")))Say(Idle(),false);
            }
            void Changed()
            {
                Want();
                bool restart=wantInput!=app.inputDevice || wantOutput!=app.outputDevice || wantEcho!=app.echoCancellation;
                if(restart) {
                    if(preview!=null)StopTest("Stopped. Test again to check the new setting.");
                    else if(Meter.State==MeterState.Failed)StopTest(Idle());
                    settle.Stop();settle.Start();
                }
                else if(wantPush!=app.pushToTalk)Apply();
                Refresh();
            }
            // Applies a device or echo change that is still settling. Safe to call at any time.
            public void Flush(){ if(!settle.Enabled)return; settle.Stop(); Apply(); Refresh(); }
            void Apply()
            {
                try { app.ApplyVoiceOptions(wantInput,wantOutput,wantPush,wantEcho,app.microphoneGain); }
                catch(Exception ex) { app.status.Text=ex.Message; if(!View.IsDisposed)Say(ex.Message,true); }
            }
            void StartTest()
            {
                SetLocalMute(true);
                Flush();
                lastPeak=0; heardAt=loudAt=Environment.TickCount-60000;
                try {
                    preview=new MediaWorker(app.playerPath,new[]{"audio","check-mic",Id(input),Id(playback),echo.Checked ? "aec" : "raw"},app,TestEvent);
                    test.Text="Stop mic test";Refresh();Meter.Display(MeterState.Opening,0);Say("Opening microphone…",false);
                }
                catch(Exception) { preview=null; Fail(); }
            }
            void TestEvent(MediaWorker worker,string value)
            {
                if(worker!=preview || View.IsDisposed)return;
                if(value=="ready"){heardAt=Environment.TickCount;Say("Waiting for the first sample…",false);}
                else if(value=="aec-unavailable"){Say("Hardware echo cancellation unavailable; using direct input.",false);}
                else if(value.StartsWith("peak ")){lastPeak=Int32.Parse(value.Substring(5));Draw();}
                else if(value=="failed")Fail();
                else if(value=="ended")StopTest("Test finished.");
            }
            void Draw()
            {
                int now=Environment.TickCount; double level=lastPeak*gain.Value/100.0;
                if(lastPeak>=2)heardAt=now;
                if(level>=100)loudAt=now;
                bool loud=unchecked((uint)(now-loudAt))<1200, quiet=unchecked((uint)(now-heardAt))>=(uint)QuietAfter;
                Meter.Display(loud ? MeterState.Loud : quiet ? MeterState.Quiet : MeterState.Live,level);
                Say(loud ? "Too loud. Lower the gain."
                    : quiet ? "No sound yet. Check the device or raise the gain."
                    : "Listening · local only",false);
            }
            void Fail()
            {
                StopTest("Could not open this microphone. Choose another device.");
                Meter.Display(MeterState.Failed,0); noteDanger=true;
                if(app.palette!=null)note.ForeColor=app.palette.Danger;
            }
            public void StopTest(string message)
            {
                if(preview!=null){var ending=preview;preview=null;ending.Dispose();}
                SetLocalMute(false);
                test.Text="Test microphone"; Meter.Display(MeterState.Idle,0); Say(message,false);Refresh();
            }
            void SetLocalMute(bool hold)
            {
                if(holdsLocalMute==hold)return;
                holdsLocalMute=hold;app.localMicTests+=hold?1:-1;
                if(!app.IsDisposed && !app.Disposing)app.TransmitVoice();
            }
        }

        int localMicTests;
        event EventHandler VoiceChanged;
        readonly ToolTip voiceTips=new ToolTip();
        readonly VoiceDockRoomButton dockChannel=new VoiceDockRoomButton();
        readonly Label dockState=LabelFor("");
        TableLayoutPanel voiceDock;

        Control BuildVoiceDock()
        {
            voiceDock=Grid(1,2); voiceDock.Tag="dock"; voiceDock.AutoSize=true;
            voiceDock.Dock=DockStyle.Top; voiceDock.Padding=Dpi.Pad(10,9,10,9); voiceDock.Margin=Padding.Empty;
            voiceDock.Paint+=(s,e)=>{
                if(palette==null)return;
                using(var pen=new Pen(palette.Hairline))e.Graphics.DrawLine(pen,0,0,voiceDock.Width,0);
            };
            voiceDock.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            voiceDock.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            voiceDock.RowStyles.Add(new RowStyle(SizeType.AutoSize));

            var roomRow=Grid(2,1); roomRow.Tag="dock"; roomRow.AutoSize=true; roomRow.Dock=DockStyle.Top;
            roomRow.Margin=Dpi.Pad(0,0,0,6);
            roomRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,100));
            roomRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute,Dpi.S(34)));
            dockChannel.Dock=DockStyle.Fill; dockChannel.Click+=(s,e)=>ShowJoinedRoom();
            voiceButton.Size=Dpi.Sz(28,28); voiceButton.Dock=DockStyle.None; voiceButton.Anchor=AnchorStyles.Right;
            voiceButton.Margin=Dpi.Pad(4,3,0,3); voiceButton.DangerState=true;
            roomRow.Controls.Add(dockChannel,0,0);
            roomRow.Controls.Add(voiceButton,1,0);
            voiceDock.Controls.Add(roomRow,0,0);

            var actions=new BufferedTablePanel{Dock=DockStyle.Top,AutoSize=true,Margin=Padding.Empty,ColumnCount=5,RowCount=1,Tag="dock"};
            var ctrls=new[]{muteButton,deafenButton,shareButton,soundboardButton,audioOptionsButton};
            for(int i=0;i<ctrls.Length;i++) {
                actions.ColumnStyles.Add(new ColumnStyle(SizeType.Percent,20));
                ctrls[i].Dock=DockStyle.Fill; ctrls[i].Height=Dpi.S(30);
                ctrls[i].Margin=Dpi.Pad(0,0,i<ctrls.Length-1?4:0,0);
                actions.Controls.Add(ctrls[i],i,0);
            }
            voiceDock.RowStyles.Add(new RowStyle(SizeType.AutoSize));
            voiceDock.Controls.Add(BuildSoundboardDockBar(),0,1);
            voiceDock.Controls.Add(actions,0,2);
            BindRoomMedia();
            Disposed+=(s,e)=>{CloseVoiceOptions();CloseMemberProfile();CloseExtrasPopovers();voiceTips.Dispose();};
            return voiceDock;
        }
        static void AnchorVoicePopover(Form popup,Control anchor)
        {
            Rectangle area=Screen.FromControl(anchor).WorkingArea;
            var top=anchor.PointToScreen(Point.Empty);
            int gap=Dpi.S(6);
            if(!area.IntersectsWith(anchor.FindForm().Bounds)){
                popup.Location=new Point(top.X,top.Y-popup.Height-gap);return;
            }
            int x=Math.Max(area.Left,Math.Min(area.Right-popup.Width,top.X));
            int y=top.Y-popup.Height-gap;
            if(y<area.Top)y=Math.Min(area.Bottom-popup.Height,top.Y+anchor.Height+gap);
            popup.Location=new Point(x,Math.Max(area.Top,y));
        }
        void SetVoiceIcon(VoiceIconButton button,string label,bool active,bool slash,bool danger=false)
        {
            if(button.AccessibleName!=label){button.AccessibleName=label;voiceTips.SetToolTip(button,label);}
            button.Active=active;button.Slashed=slash;button.DangerState=danger;button.Aim();button.Invalidate();
        }
        void RefreshVoiceDock()
        {
            var changed=VoiceChanged; if(changed!=null)changed(this,EventArgs.Empty);
            if(voiceDock==null)return;
            UpdateVoiceRoster();
            UpdateRoomStage();
            UpdateSelfDetails();
            UpdateReturnToVoiceButton();
            UpdateBreadcrumbs();
            var room=mediaRoom;
            voiceDock.Visible=voiceConnected && room!=null;
            if(!voiceConnected || room==null)return;
            string state=localMicTests>0 ? "Testing mic" : deafened ? "Deafened" : playbackReady ? "Connected" : output==null ? "Playback unavailable" : "Connecting…";
            dockState.Text=state;
            dockChannel.Text=room.name;
            dockChannel.StatusText=state;
            dockChannel.StatusLive=playbackReady && !deafened && localMicTests==0;
            dockChannel.ServerName=currentServerLabel.Text;
            dockChannel.AccessibleName="Return to voice channel, "+room.name;
            dockChannel.Invalidate();
            bool micMuted=localMicTests>0 || microphone==null || muted || deafened || (pushToTalk && !talking);
            bool micDanger=muted || deafened;
            string mic=microphone==null?"Enable microphone":pushToTalk?"Hold to talk":muted?"Unmute microphone":"Mute microphone";
            SetVoiceIcon(muteButton,mic,false,micMuted,micDanger);
            SetVoiceIcon(deafenButton,deafened?"Undeafen":"Deafen",false,deafened,deafened);
            SetVoiceIcon(shareButton,screenShare==null?"Share screen":"Stop sharing",screenShare!=null,false,false);
            SetVoiceIcon(soundboardButton,"Soundboard",soundboardPopover!=null && soundboardPopover.Visible,false,false);
            SetVoiceIcon(audioOptionsButton,"Voice settings",voiceOptions!=null && voiceOptions.Visible,false,false);
            SetVoiceIcon(voiceButton,"Leave voice channel",false,false,true);
            RefreshSoundboardDockBar();
        }

        async Task JoinVoiceChannel(Channel chosen)
        {
            var target=availableChannels.FirstOrDefault(c=>c.accessible && c.kind=="voice" && c.channel_id==chosen.channel_id);
            if(target==null || membership==null)return;
            var current=mediaRoom;
            if(voiceConnected && current!=null && current.channel_id==target.channel_id){ShowJoinedRoom();return;}
            bool keepMuted=muted,keepDeaf=deafened,keepMicrophone=voiceConnected && microphone!=null;
            if(!voiceConnected){
                if(voicePrefs.Join==2){
                    var decision=AskJoinVoice(target.name);
                    if(!decision.HasValue){SelectViewedNode(viewingVoice?mediaRoom:selected);return;}
                    keepMicrophone=decision.Value;
                }else keepMicrophone=voicePrefs.Join==1;
            }
            ClearRoom();mediaRoom=target;
            if (desktopSuperseded) { desktopSuperseded = false; if (supersededBanner != null) supersededBanner.Visible = false; }
            await RefreshOnlineMembers(true);
            await LoadRoom();
            if(roomCount.Text=="Presence unavailable."){status.Text=roomCount.Text;return;}
            if (mediaRoom==null) return;
            deafened=keepDeaf;
            StartVoice(keepMicrophone ? inputDevice??"default" : inputDevice,outputDevice,pushToTalk,echoCancellation,keepMuted,keepMicrophone);
            ShowJoinedRoom();
            await RefreshOnlineMembers();
        }
    }
}

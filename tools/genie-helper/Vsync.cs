// VsyncDriver, copied from MacDock mac-dock/Anim.cs (lines 30-244) for the experimental genie helper.
using System;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace MacDock
{
    // Drives animation frames at the monitor's refresh rate: a worker waits on the compositor (DwmFlush returns
    // once per refresh) and posts one step to the UI thread per vsync. Idle (no worker wakeups) until Wake().
    // Dt is the smoothed refresh interval; Frame() turns a measured frame gap into a stable physics dt.
    sealed class VsyncDriver : IDisposable
    {
        [DllImport("dwmapi.dll")] static extern int DwmFlush();
        [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint ms);

        readonly System.Windows.Forms.Control owner;
        readonly Action step;
        readonly System.Threading.ManualResetEventSlim gate = new System.Threading.ManualResetEventSlim(false);
        volatile bool active, closing;
        volatile float dt = DisplayDt(null);
        int pending;
        long busySince, stepEnd, stepBegan; // Stopwatch ticks
        long minGap; // Stopwatch ticks between steps while only slow loops run
        // At most this many steps a second (0: every refresh). For effects that loop at rest, so a fast display costs no extra CPU.
        public int Limit { set { System.Threading.Interlocked.Exchange(ref minGap, value > 0 ? Stopwatch.Frequency / value * 9 / 10 : 0); } }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Ansi)]
        struct DEVMODE
        {
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
            public short dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra;
            public int dmFields, dmPositionX, dmPositionY, dmDisplayOrientation, dmDisplayFixedOutput;
            public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
            [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
            public short dmLogPixels;
            public int dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency, dmICMMethod, dmICMIntent, dmMediaType, dmDitherType, dmReserved1, dmReserved2, dmPanningWidth, dmPanningHeight;
        }
        [DllImport("user32.dll", CharSet = CharSet.Ansi)] static extern bool EnumDisplaySettings(string dev, int mode, ref DEVMODE dm);

        // Per-monitor vblank wait (D3DKMT): ticks exactly at the refresh rate of the monitor the window is on, even with
        // mixed-rate monitors, where DwmFlush beats between both. Falls back to DwmFlush when unavailable.
        [StructLayout(LayoutKind.Sequential)] struct OpenAdapter { public IntPtr hdc; public uint hAdapter, luidLo; public int luidHi; public uint src; }
        [StructLayout(LayoutKind.Sequential)] struct WaitVblank { public uint hAdapter, hDevice, src; }
        [StructLayout(LayoutKind.Sequential)] struct CloseAdapter { public uint hAdapter; }
        [DllImport("gdi32.dll")] static extern int D3DKMTOpenAdapterFromHdc(ref OpenAdapter a);
        [DllImport("gdi32.dll")] static extern int D3DKMTCloseAdapter(ref CloseAdapter a);
        [DllImport("gdi32.dll")] static extern int D3DKMTWaitForVerticalBlankEvent(ref WaitVblank w);
        [DllImport("gdi32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CreateDC(string drv, string dev, string port, IntPtr init);
        [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
        [DllImport("user32.dll")] static extern IntPtr MonitorFromWindow(IntPtr hwnd, uint flags);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool GetMonitorInfo(IntPtr mon, ref MONITORINFOEX mi);
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct MONITORINFOEX { public int cbSize; public int l, t, r, b, wl, wt, wr, wb, flags; [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dev; }

        // Off: waiting on raw vblank events made the user's monitor glitch while scrolling/hovering. Back to the compositor tick.
        const bool UseVblankWait = false; // per-monitor vblank, self-checking: drops to the compositor tick (DwmFlush) for good if its timing is off
        bool vblankBad; int offRate;
        IntPtr curMon; WaitVblank wait; bool haveWait; volatile bool recheck = true; volatile string devName;
        internal static float DisplayDt(string dev)
        {
            try
            {
                DEVMODE dm = new DEVMODE(); dm.dmSize = (short)Marshal.SizeOf(typeof(DEVMODE));
                float cached;
                lock (rates) if (rates.TryGetValue(dev ?? "", out cached)) return cached;
                if (EnumDisplaySettings(dev, -1, ref dm) && dm.dmDisplayFrequency > 1)
                {
                    // The fastest mode the monitor offers at the resolution it is showing now.
                    int w = dm.dmPelsWidth, h = dm.dmPelsHeight, hz = dm.dmDisplayFrequency;
                    for (int i = 0; EnumDisplaySettings(dev, i, ref dm); i++)
                        if (dm.dmPelsWidth == w && dm.dmPelsHeight == h && dm.dmDisplayFrequency > hz) hz = dm.dmDisplayFrequency;
                    lock (rates) rates[dev ?? ""] = 1f / hz;
                    return 1f / hz;
                }
            }
            catch { }
            return 1f / 60;
        }

        static readonly System.Collections.Generic.Dictionary<string, float> rates = new System.Collections.Generic.Dictionary<string, float>();
        static volatile int displayGen;
        int seenGen;
        // Displays or scaling changed: every driver reads its monitor's rate again on its next wake or step.
        internal static void DisplaysChanged() { lock (rates) rates.Clear(); displayGen++; }
        static VsyncDriver() { try { Microsoft.Win32.SystemEvents.DisplaySettingsChanged += (s, e) => DisplaysChanged(); } catch { } }

        // UI thread: which monitor is the window on now? Cheap; re-run on every wake and step so a moved window re-targets.
        void CheckMonitor()
        {
            try
            {
                if (!owner.IsHandleCreated) return;
                IntPtr m = MonitorFromWindow(owner.Handle, 2);
                int gen = displayGen;
                if (m == curMon && gen == seenGen) return;
                seenGen = gen;
                MONITORINFOEX mi = new MONITORINFOEX(); mi.cbSize = Marshal.SizeOf(typeof(MONITORINFOEX));
                if (!GetMonitorInfo(m, ref mi)) return;
                curMon = m; devName = mi.dev; dt = DisplayDt(mi.dev); recheck = true; // refine from measured ticks if the vblank wait is unavailable
            }
            catch { }
        }

        // Worker thread: (re)open the output of the current monitor.
        void OpenOutput()
        {
            recheck = false;
            if (haveWait) { try { CloseAdapter c = new CloseAdapter { hAdapter = wait.hAdapter }; D3DKMTCloseAdapter(ref c); } catch { } haveWait = false; }
            string dev = devName; if (dev == null || !UseVblankWait || vblankBad) return;
            try
            {
                IntPtr dc = CreateDC(dev, null, null, IntPtr.Zero);
                if (dc == IntPtr.Zero) return;
                OpenAdapter oa = new OpenAdapter { hdc = dc };
                int r = D3DKMTOpenAdapterFromHdc(ref oa);
                DeleteDC(dc);
                if (r == 0) { wait = new WaitVblank { hAdapter = oa.hAdapter, src = oa.src }; haveWait = true; }
            }
            catch { }
        }

        // Blocks until the next vblank of the window's monitor (or a compositor tick if that isn't available).
        void WaitFrame()
        {
            if (recheck) OpenOutput();
            if (haveWait) { try { if (D3DKMTWaitForVerticalBlankEvent(ref wait) == 0) return; } catch { } haveWait = false; }
            // Compositor clock: ticks exactly at the DWM composition rate. DwmFlush returned every 7-20 ms on mixed-rate
            // monitors, halving animation frame rates. Where the clock doesn't tick (timeouts), DwmFlush takes over for a while.
            if (Environment.TickCount - dcompRetryAt >= 0)
            {
                try
                {
                    if (DCompositionWaitForCompositorClock(0, IntPtr.Zero, 25) == 0) { dcompMisses = 0; return; } // 0: a tick
                    if (++dcompMisses >= 4) { dcompMisses = 0; dcompRetryAt = Environment.TickCount + 10000; }
                    else return;
                }
                catch { dcompRetryAt = Environment.TickCount + int.MaxValue / 2; } // not on this Windows
            }
            if (DwmFlush() != 0) System.Threading.Thread.Sleep(4); // DWM off: ~250 Hz polling
        }
        [DllImport("dcomp.dll")] static extern uint DCompositionWaitForCompositorClock(uint count, IntPtr handles, uint timeout);
        int dcompMisses, dcompRetryAt = Environment.TickCount;

        public VsyncDriver(System.Windows.Forms.Control owner, Action step)
        {
            this.owner = owner;
            this.step = step;
            new System.Threading.Thread(Loop) { IsBackground = true, Name = "vsync", Priority = System.Threading.ThreadPriority.AboveNormal }.Start();
        }

        // Steps run on this driver's own thread instead of the UI thread (the step must not touch controls).
        public bool OffThread;
        public bool Active { get { return active; } }
        public double Dt { get { return dt; } }

        public void Wake() { CheckMonitor(); active = true; gate.Set(); }
        public void Sleep() { active = false; gate.Reset(); }

        // The time to advance by for a measured frame gap. Gaps of about one refresh are evened out so springs don't jitter,
        // but the difference is carried over, so motion always runs at real time whatever rate the frames arrive at.
        double lag;
        public double Frame(double real)
        {
            double step = dt;
            if (real >= step * 1.6) { lag = 0; return real; }
            lag += real - step;
            double used = Math.Max(0, step + lag * 0.25);
            lag -= used - step;
            return used;
        }

        void Loop()
        {
            timeBeginPeriod(1);
            long prev = 0;
            while (!closing)
            {
                if (!active) { prev = 0; gate.Wait(250); continue; }
                WaitFrame();
                long t =Stopwatch.GetTimestamp();
                if (prev != 0)
                {
                    double d = (t - prev) / (double)Stopwatch.Frequency;
                    if (!haveWait && d > 1.0 / 300 && d < 1.0 / 30) dt = (float)(dt * 0.85 + d * 0.15);
                    else if (haveWait) { if (d < dt * 0.5 || d > dt * 1.7) { if (++offRate > 12) { vblankBad = true; recheck = true; offRate = 0; } } else if (offRate > 0) offRate--; } // wait ticking off the monitor rate: give up on it
                }
                prev = t;
                if (closing || !active || !owner.IsHandleCreated) continue;
                if (OffThread) { step(); continue; }
                long wait = System.Threading.Interlocked.Read(ref minGap);
                if (wait != 0 && t - System.Threading.Interlocked.Read(ref stepBegan) < wait) continue;
                // WinForms drains a control's callback queue before returning to the message loop, so a frame queued while a slow
                // step is still running keeps input and other windows waiting for good. Queue only between steps, after a
                // short gap. (A step running over 0.5 s is a modal loop, e.g. drag and drop: keep its frames coming.)
                long busy = System.Threading.Interlocked.Read(ref busySince);
                if (busy != 0 && t - busy < Stopwatch.Frequency / 2) continue;
                if (t - System.Threading.Interlocked.Read(ref stepEnd) < Stopwatch.Frequency / 1000) continue;
                if (System.Threading.Interlocked.Exchange(ref pending, 1) == 0)
                {
                    try { owner.BeginInvoke(new Action(RunStep)); }
                    catch { System.Threading.Interlocked.Exchange(ref pending, 0); }
                }
            }
        }

        void RunStep()
        {
            long was = System.Threading.Interlocked.Exchange(ref busySince, Stopwatch.GetTimestamp());
            System.Threading.Interlocked.Exchange(ref pending, 0);
            System.Threading.Interlocked.Exchange(ref stepBegan, Stopwatch.GetTimestamp());
            try { CheckMonitor(); if (active) step(); }
            finally
            {
                System.Threading.Interlocked.Exchange(ref busySince, was);
                System.Threading.Interlocked.Exchange(ref stepEnd, Stopwatch.GetTimestamp());
            }
        }

        public void Dispose() { closing = true; gate.Set(); }
    }

    // Drop-in for a short WinForms Timer used for fades: Tick fires once per display refresh instead of every ~15.6 ms.
}

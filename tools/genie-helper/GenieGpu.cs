// The genie effect drawn by Windows' compositor on the graphics card (Genie.cs keeps the CPU path as the fallback).
// The copy of the window is uploaded once as a surface; thin horizontal strips of it are visuals whose position and width
// are expressions of a few shared values (how far the sides have bent, how far the picture has slid), and those values are
// keyframe animations. The compositor runs the whole flight itself at the display's refresh rate: nothing is redrawn or
// copied per frame, so a frame can neither be late because the dock is busy nor show half old, half new.
// The strip layout and expressions follow Muelle (github.com/crafter-station/Muelle, MIT), apps/dock/src/flight.rs.

using System;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.Numerics;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Windows.Forms;
using Windows.Graphics.DirectX;
using Windows.UI.Composition;

namespace MacDock
{
    sealed partial class GenieGpu : IDisposable
    {
        [ComImport, Guid("29E691FA-4567-4DCA-B319-D0F207EB6807"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface ICompositorDesktopInterop { [PreserveSig] int CreateDesktopWindowTarget(IntPtr hwnd, bool topmost, out IntPtr target); }

        [ComImport, Guid("25297D5C-3AD4-4C9C-B5CF-E36A38512330"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface ICompositorInterop
        {
            [PreserveSig] int CreateCompositionSurfaceForHandle(IntPtr handle, out IntPtr surface);
            [PreserveSig] int CreateCompositionSurfaceForSwapChain(IntPtr swapChain, out IntPtr surface);
            [PreserveSig] int CreateGraphicsDevice(IntPtr renderingDevice, out IntPtr device);
        }

        [ComImport, Guid("FD04E6E3-FE0C-4C3C-AB19-A07601A576EE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
        interface ICompositionDrawingSurfaceInterop
        {
            [PreserveSig] int BeginDraw(IntPtr updateRect, ref Guid iid, out IntPtr updateObject, out Offset updateOffset);
            [PreserveSig] int EndDraw();
        }

        [StructLayout(LayoutKind.Sequential)] struct Offset { public int X, Y; }
        [StructLayout(LayoutKind.Sequential)] struct Box { public int Left, Top, Front, Right, Bottom, Back; }
        [StructLayout(LayoutKind.Sequential)] struct DispatcherQueueOptions { public int Size, ThreadType, ApartmentType; }
        [UnmanagedFunctionPointer(CallingConvention.StdCall)]
        delegate void UpdateSubresource(IntPtr context, IntPtr resource, int subresource, ref Box box, IntPtr data, int rowPitch, int depthPitch);

        [DllImport("CoreMessaging.dll")] static extern int CreateDispatcherQueueController(DispatcherQueueOptions options, out IntPtr controller);
        [DllImport("d3d11.dll")] static extern int D3D11CreateDevice(IntPtr adapter, int driverType, IntPtr software, int flags, IntPtr levels, int count, int sdk, out IntPtr device, out int level, out IntPtr context);
        [DllImport("dwmapi.dll")] static extern int DwmSetWindowAttribute(IntPtr h, int attr, ref int value, int size);
        [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
        [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int index);

        // Every strip costs the compositor work each frame: on a 1920x1080 120 Hz screen 340 strips gave about 75 frames a
        // second and 163 about 115, while up to 130 held 120. Trapezoid strips keep the sides smooth with 100.
        const int StripRows = 6, MaxStrips = 100, Samples = 60;
        public const int LeadMs = 20; // the first picture holds this long, so the stand-in is gone before anything moves

        sealed class Surface : NativeWindow
        {
            protected override void WndProc(ref Message m)
            {
                if (m.Msg == 0x84) { m.Result = (IntPtr)(-1); return; } // click-through
                base.WndProc(ref m);
            }
        }

        sealed class Strip { public SpriteVisual Visual; public CompositionSurfaceBrush Brush; }

        readonly Surface window = new Surface();
        IntPtr device, context;
        UpdateSubresource upload;
        Compositor compositor;
        CompositionTarget target;
        ContainerVisual root;
        CompositionGraphicsDevice graphics;
        CompositionDrawingSurface picture;
        CompositionPropertySet drive, edges;
        // The expressions are made once (at start-up) and given new numbers for each flight: making a few hundred of them
        // at the start of a flight delayed its first movement by some 30 ms.
        readonly List<ExpressionAnimation> places = new List<ExpressionAnimation>(), lines = new List<ExpressionAnimation>();
        readonly List<Strip> strips = new List<Strip>();
        // The flight's numbers, kept so a click mid-flight can retarget the pose from where the picture is.
        bool fGenie; string fStyle;
        float fTravel, fMouth, fBelow, fWinT, fH, fW, fWinL, fIconL, fSize, fDW, fCx, fCy, fIconX, fIconY;
        Rectangle screen;
        int used, flight;
        volatile int committed; // the flight whose first frame the compositor has taken

        public IntPtr Handle { get { return window.Handle; } }
        public bool Committed { get { return committed == flight; } }

        // Null when this PC cannot do it (the caller then draws on the processor).
        [MethodImpl(MethodImplOptions.NoInlining)]
        public static GenieGpu Create(Rectangle screen)
        {
            var g = new GenieGpu();
            try { g.Start(screen); return g; }
            catch (Exception ex)
            {
                Program.Log("GENIE on the graphics card is not available: " + ex.Message);
                try { g.Dispose(); } catch { }
                return null;
            }
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        void Start(Rectangle bounds)
        {
            screen = bounds;
            IntPtr controller; // lives as long as the thread
            CreateDispatcherQueueController(new DispatcherQueueOptions { Size = 12, ThreadType = 2, ApartmentType = 0 }, out controller);

            int level;
            int hr = D3D11CreateDevice(IntPtr.Zero, 1, IntPtr.Zero, 0x20, IntPtr.Zero, 0, 7, out device, out level, out context); // hardware, BGRA
            if (hr < 0) throw new COMException("D3D11CreateDevice", hr);
            IntPtr table = Marshal.ReadIntPtr(context);
            upload = (UpdateSubresource)Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(table, 48 * IntPtr.Size), typeof(UpdateSubresource));

            compositor = new Compositor();
            IntPtr raw;
            hr = ((ICompositorInterop)(object)compositor).CreateGraphicsDevice(device, out raw);
            if (hr < 0) throw new COMException("CreateGraphicsDevice", hr);
            graphics = (CompositionGraphicsDevice)Marshal.GetObjectForIUnknown(raw);
            Marshal.Release(raw);

            // popup; tool window, no-activate, no redirection bitmap, click-through, topmost
            window.CreateHandle(new CreateParams { Style = unchecked((int)0x80000000), ExStyle = 0x80 | 0x08000000 | 0x00200000 | 0x80000 | 0x20 | 0x8, X = screen.Left, Y = screen.Top, Width = screen.Width, Height = screen.Height });
            int yes = 1;
            DwmSetWindowAttribute(window.Handle, 3, ref yes, 4);  // no show / hide animation
            DwmSetWindowAttribute(window.Handle, 33, ref yes, 4); // square corners
            Cloak(true);
            hr = ((ICompositorDesktopInterop)(object)compositor).CreateDesktopWindowTarget(window.Handle, false, out raw);
            if (hr < 0) throw new COMException("CreateDesktopWindowTarget", hr);
            target = (CompositionTarget)Marshal.GetObjectForIUnknown(raw);
            Marshal.Release(raw);
            root = compositor.CreateContainerVisual();
            root.IsVisible = false;
            target.Root = root;
            SetWindowPos(window.Handle, new IntPtr(-1), 0, 0, 0, 0, 0x0010 | 0x0002 | 0x0001 | 0x0040);

            // Made now, so the first effect starts as quickly as the later ones: the strips, and the first use of the card.
            Grow(Math.Min(MaxStrips, screen.Height / StripRows));
            drive = compositor.CreatePropertySet();
            edges = compositor.CreatePropertySet();
            foreach (string name in new[] { "bend", "shift", "clip" }) drive.InsertScalar(name, 0); // stopping what does not exist throws
            for (int i = 0; i < MaxStrips; i++) Place(i);
            for (int i = 0; i <= MaxStrips; i++) Line(i);
            foreach (Strip s in strips) s.Visual.IsVisible = false;
            IntPtr blank = Marshal.AllocHGlobal(64 * 64 * 4);
            try
            {
                for (int i = 0; i < 64 * 64; i++) Marshal.WriteInt32(blank, i * 4, 0);
                Upload(blank, 64, 64);
                picture.Dispose(); picture = null;
            }
            finally { Marshal.FreeHGlobal(blank); }
            RuntimeHelpers.PrepareMethod(typeof(GenieGpu).GetMethod("Fly").MethodHandle);
        }

        void Grow(int count)
        {
            while (strips.Count < count)
            {
                var s = new Strip { Visual = compositor.CreateSpriteVisual(), Brush = compositor.CreateSurfaceBrush() };
                s.Brush.Stretch = CompositionStretch.None;
                s.Brush.HorizontalAlignmentRatio = 0;
                s.Brush.VerticalAlignmentRatio = 0;
                s.Visual.Brush = s.Brush;
                s.Visual.BorderMode = CompositionBorderMode.Soft; // smooth slanted sides
                root.Children.InsertAtTop(s.Visual);
                strips.Add(s);
            }
        }

        void Cloak(bool on) { int v = on ? 1 : 0; DwmSetWindowAttribute(window.Handle, 13, ref v, 4); }

        static double Clamp(double x) { return Math.Max(0, Math.Min(1, x)); }
        static double Ease(double x) { x = Clamp(x); return x * x * (3 - 2 * x); }

        // Uploads the copy, builds the strips in their first positions and starts the flight (stacked just below 'under').
        // pixels is premultiplied BGRA of rest's size; rest and icon are in screen coordinates.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Fly(IntPtr pixels, object copy, Rectangle bounds, Rectangle rest, Point icon, double iconSize, bool minimizing, string style, double ms, IntPtr under)
        {
            if (bounds != screen)
            {
                screen = bounds;
                SetWindowPos(window.Handle, IntPtr.Zero, screen.Left, screen.Top, screen.Width, screen.Height, 0x0010 | 0x0004);
            }
            flight++;
            Keep(pixels, rest.Width, rest.Height, copy);

            float winL = rest.Left - screen.Left, winT = rest.Top - screen.Top, w = rest.Width, h = rest.Height;
            float iconL = (float)(icon.X - iconSize / 2) - screen.Left, mouth = (float)(icon.Y + iconSize / 2) - screen.Top;
            float iconT = (float)(icon.Y - iconSize / 2) - screen.Top, size = (float)iconSize;
            var linear = compositor.CreateLinearEasingFunction();
            var time = TimeSpan.FromMilliseconds(ms);

            bool genie = style != "scale" && style != "fade";
            used = genie ? Math.Max(1, Math.Min(MaxStrips, rest.Height / StripRows)) : 1;
            fGenie = genie; fStyle = style; fWinL = winL; fWinT = winT; fW = w; fH = h; fIconL = iconL; fSize = size;
            fCx = winL + w / 2; fCy = winT + h / 2; fIconX = icon.X - screen.Left; fIconY = icon.Y - screen.Top;
            fTravel = Math.Max(0, mouth - winT); fMouth = mouth; fBelow = Math.Max(0, winT + h - mouth);
            fDW = size - w;
            Grow(used);
            for (int i = 0; i < strips.Count; i++) strips[i].Visual.IsVisible = i < used;

            if (genie)
            {
                var bend = compositor.CreateScalarKeyFrameAnimation();
                var shift = compositor.CreateScalarKeyFrameAnimation();
                var clip = compositor.CreateScalarKeyFrameAnimation();
                for (int k = 0; k <= Samples; k++)
                {
                    double t = k / (double)Samples, p = minimizing ? t : 1 - t; // 0 = window in place, 1 = inside the icon
                    float bv, sv, cv; Pose(p, out bv, out sv, out cv);
                    if (k == 0) { drive.InsertScalar("bend", bv); drive.InsertScalar("shift", sv); drive.InsertScalar("clip", cv); }
                    bend.InsertKeyFrame((float)t, bv, linear);
                    shift.InsertKeyFrame((float)t, sv, linear);
                    clip.InsertKeyFrame((float)t, cv, linear);
                }
                bend.Duration = shift.Duration = clip.Duration = time;
                foreach (var a in new[] { bend, shift, clip }) Hold(a);

                // A strip is a trapezoid between two rows of the picture: each row is its resting place plus the slide, stops
                // at the icon, and is as far into the funnel as that height says. How far is worked out once per row line.
                float span = Math.Max(40, iconT - winT);
                Edge(0, winT, winT, span);
                for (int i = 0; i < used; i++)
                {
                    int top = (int)((long)i * rest.Height / used), end = (int)((long)(i + 1) * rest.Height / used), rows = end - top;
                    Strip s = strips[i];
                    s.Brush.Surface = picture;
                    s.Brush.TransformMatrix = Matrix3x2.CreateTranslation(0, -top);
                    // One row more than its share, drawn over the next strip's identical row: no seam between the two.
                    s.Visual.Size = new Vector2(w, rows + (i < used - 1 ? 1 : 0));
                    s.Visual.Offset = Vector3.Zero;
                    s.Visual.Scale = Vector3.One;
                    s.Visual.Opacity = 1;
                    Edge(i + 1, winT + end, winT, span);
                    ExpressionAnimation place = Place(i);
                    place.SetScalarParameter("l", winL);
                    place.SetScalarParameter("dl", iconL - winL);
                    place.SetScalarParameter("w", w);
                    place.SetScalarParameter("dw", size - w);
                    place.SetScalarParameter("y0", winT + top);
                    place.SetScalarParameter("y1", winT + end);
                    place.SetScalarParameter("rows", rows);
                    s.Visual.StartAnimation("TransformMatrix", place);
                }
                drive.StartAnimation("bend", bend);
                drive.StartAnimation("shift", shift);
                drive.StartAnimation("clip", clip);
            }
            else
            {
                Strip s = strips[0];
                s.Visual.TransformMatrix = Matrix4x4.Identity;
                s.Brush.Surface = picture;
                s.Brush.TransformMatrix = Matrix3x2.Identity;
                s.Visual.Size = new Vector2(w, h);
                var offset = compositor.CreateVector3KeyFrameAnimation();
                var scale = compositor.CreateVector3KeyFrameAnimation();
                var fade = compositor.CreateScalarKeyFrameAnimation();
                for (int k = 0; k <= Samples; k++)
                {
                    double t = k / (double)Samples, p = minimizing ? t : 1 - t;
                    Vector3 o, z; float alpha; ScalePose(p, out o, out z, out alpha);
                    if (k == 0) { s.Visual.Offset = o; s.Visual.Scale = z; s.Visual.Opacity = alpha; }
                    offset.InsertKeyFrame((float)t, o, linear);
                    scale.InsertKeyFrame((float)t, z, linear);
                    fade.InsertKeyFrame((float)t, alpha, linear);
                }
                offset.Duration = scale.Duration = fade.Duration = time;
                Hold(offset); Hold(scale); Hold(fade);
                s.Visual.StartAnimation("Offset", offset);
                s.Visual.StartAnimation("Scale", scale);
                s.Visual.StartAnimation("Opacity", fade);
            }

            root.IsVisible = true;
            SetWindowPos(window.Handle, under, 0, 0, 0, 0, 0x0010 | 0x0002 | 0x0001);
            Cloak(false);
            // The layer must be above every ordinary window; stacked under a window that is not topmost it would not be, and
            // the windows it covers would show through the effect.
            if ((GetWindowLong(window.Handle, -20) & 0x8) == 0)
                Program.Log("GENIE layer is not topmost (stacked under 0x" + under.ToString("X") + ")");
            int mine = flight;
            compositor.RequestCommitAsync().Completed = (a, status) => committed = mine;
        }

        // The matrix that maps strip i's rectangle onto its trapezoid between the row lines i and i + 1; its fourth column
        // narrows it (k = top / bottom width).
        ExpressionAnimation Place(int i)
        {
            while (places.Count <= i)
            {
                int n = places.Count;
                string u = "e.c" + n, v = "e.c" + (n + 1), yt = "Min(y0 + d.shift, d.clip)", yb = "Min(y1 + d.shift, d.clip)";
                string xt = "(l + dl * " + u + ")", xb = "(l + dl * " + v + ")", k = "((w + dw * " + u + ") / (w + dw * " + v + "))";
                edges.InsertScalar("c" + n, 0);
                edges.InsertScalar("c" + (n + 1), 0);
                drive.InsertScalar("shift", 0);
                drive.InsertScalar("clip", 0);
                var a = compositor.CreateExpressionAnimation("Matrix4x4((w + dw * " + u + ") / w, 0, 0, 0, (" + k + " * " + xb + " - " + xt + ") / rows, (" +
                    k + " * " + yb + " - " + yt + ") / rows, 0, (" + k + " - 1) / rows, 0, 0, 1, 0, " + xt + ", " + yt + ", 0, 1)");
                a.SetReferenceParameter("d", drive);
                a.SetReferenceParameter("e", edges);
                places.Add(a);
            }
            return places[i];
        }

        ExpressionAnimation Line(int i)
        {
            while (lines.Count <= i)
            {
                var a = compositor.CreateExpressionAnimation("(1 - Cos(3.14159265 * Clamp((Min(y + d.shift, d.clip) - winT) / span, 0, 1))) * 0.5 * d.bend");
                a.SetReferenceParameter("d", drive);
                lines.Add(a);
            }
            return lines[i];
        }

        // How far into the funnel (0 to the bend) the row line resting at height y is, as edges.c<i>.
        void Edge(int i, float y, float winT, float span)
        {
            edges.InsertScalar("c" + i, 0);
            ExpressionAnimation a = Line(i);
            a.SetScalarParameter("y", y);
            a.SetScalarParameter("winT", winT);
            a.SetScalarParameter("span", span);
            edges.StartAnimation("c" + i, a);
        }

        static void Hold(KeyFrameAnimation a)
        {
            a.DelayTime = TimeSpan.FromMilliseconds(LeadMs);
            a.DelayBehavior = AnimationDelayBehavior.SetInitialValueBeforeDelay;
        }

        // The last copy handed over stays on the card (one window's worth), so a flight of that same copy, such as the
        // restore after a minimize or a copy made ready beforehand, starts without uploading it again.
        object kept;

        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Keep(IntPtr pixels, int w, int h, object copy)
        {
            if (compositor == null || (copy != null && ReferenceEquals(copy, kept) && picture != null)) return;
            kept = null;
            Upload(pixels, w, h);
            kept = copy;
        }

        void Upload(IntPtr pixels, int w, int h)
        {
            if (picture != null) { picture.Dispose(); picture = null; }
            picture = graphics.CreateDrawingSurface2(new Windows.Graphics.SizeInt32 { Width = w, Height = h }, DirectXPixelFormat.B8G8R8A8UIntNormalized, DirectXAlphaMode.Premultiplied);
            var draw = (ICompositionDrawingSurfaceInterop)(object)picture;
            Guid texture2D = new Guid("6f15aaf2-d208-4e89-9ab4-489535d34f9c");
            IntPtr texture;
            Offset at; // the surface is a region of a larger texture
            int hr = draw.BeginDraw(IntPtr.Zero, ref texture2D, out texture, out at);
            if (hr < 0) throw new COMException("BeginDraw", hr);
            try
            {
                var box = new Box { Left = at.X, Top = at.Y, Right = at.X + w, Bottom = at.Y + h, Back = 1 };
                upload(context, texture, 0, ref box, pixels, w * 4, 0);
            }
            finally
            {
                Marshal.Release(texture);
                hr = draw.EndDraw();
            }
            if (hr < 0) throw new COMException("EndDraw", hr);
        }

        // The picture of a window, unmoving, exactly where it was (screen coordinates), stacked just below 'under'.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Still(IntPtr pixels, object copy, Rectangle bounds, Rectangle at, IntPtr under)
        {
            if (bounds != screen)
            {
                screen = bounds;
                SetWindowPos(window.Handle, IntPtr.Zero, screen.Left, screen.Top, screen.Width, screen.Height, 0x0010 | 0x0004);
            }
            flight++;
            Keep(pixels, at.Width, at.Height, copy);
            used = 1;
            Grow(used);
            for (int i = 0; i < strips.Count; i++) strips[i].Visual.IsVisible = i < used;
            Strip s = strips[0];
            s.Visual.TransformMatrix = Matrix4x4.Identity;
            s.Brush.Surface = picture;
            s.Brush.TransformMatrix = Matrix3x2.Identity;
            s.Visual.Size = new Vector2(at.Width, at.Height);
            s.Visual.Offset = new Vector3(at.Left - screen.Left, at.Top - screen.Top, 0);
            s.Visual.Scale = Vector3.One;
            s.Visual.CenterPoint = Vector3.Zero;
            s.Visual.Opacity = 1;
            root.IsVisible = true;
            SetWindowPos(window.Handle, under, 0, 0, 0, 0, 0x0010 | 0x0002 | 0x0001);
            Cloak(false);
            // The layer must be above every ordinary window; stacked under a window that is not topmost it would not be, and
            // the windows it covers would show through the effect.
            if ((GetWindowLong(window.Handle, -20) & 0x8) == 0)
                Program.Log("GENIE layer is not topmost (stacked under 0x" + under.ToString("X") + ")");
            int mine = flight;
            compositor.RequestCommitAsync().Completed = (a, status) => committed = mine;
        }

        // The still picture grows or shrinks to 'to' (screen coordinates), like macOS zooming a window. Hide() stops it.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Glide(Rectangle from, Rectangle to, int ms)
        {
            Strip s = strips[0];
            var ease = compositor.CreateCubicBezierEasingFunction(new Vector2(0.4f, 0f), new Vector2(0.2f, 1f));
            var move = compositor.CreateVector3KeyFrameAnimation();
            // one scale for both directions, centred in the new frame: stretching it would distort the text
            float k = Math.Min(to.Width / (float)from.Width, to.Height / (float)from.Height);
            move.InsertKeyFrame(1f, new Vector3(to.Left - screen.Left + (to.Width - from.Width * k) / 2, to.Top - screen.Top + (to.Height - from.Height * k) / 2, 0), ease);
            move.Duration = TimeSpan.FromMilliseconds(ms);
            var size = compositor.CreateVector3KeyFrameAnimation();
            size.InsertKeyFrame(1f, new Vector3(k, k, 1), ease);
            size.Duration = move.Duration;
            s.Visual.StartAnimation("Offset", move);
            s.Visual.StartAnimation("Scale", size);
        }

        // A window opening or closing like on macOS: the still picture grows or shrinks slightly about its middle and fades.
        // Called right after Still(), so the first frame shown is already the animation's first.
        public System.Drawing.Point From;      // Pop grows out of (and returns to) this screen point; empty: from its centre

        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Pop(bool open, int ms, float solid)
        {
            Strip s = strips[0];
            s.Visual.CenterPoint = new Vector3(s.Visual.Size.X / 2, s.Visual.Size.Y / 2, 0);
            var ease = compositor.CreateCubicBezierEasingFunction(new Vector2(0.215f, 0.61f), new Vector2(0.355f, 1f)); // = Tokens.EaseOut, as the Launchpad: one smooth curve, no overshoot
            float from = Tokens.PopFrom;
            if (!From.IsEmpty)
            {
                // the centre of scaling that puts the small picture's middle on the point; the middle then travels straight
                from = 0.3f;
                float qx = From.X - screen.Left - s.Visual.Offset.X, qy = From.Y - screen.Top - s.Visual.Offset.Y;
                s.Visual.CenterPoint = new Vector3((qx - from * s.Visual.Size.X / 2) / (1 - from), (qy - from * s.Visual.Size.Y / 2) / (1 - from), 0);
            }
            Vector3 small = new Vector3(from, from, 1);
            var size = compositor.CreateVector3KeyFrameAnimation();
            size.InsertKeyFrame(0f, open ? small : Vector3.One);
            size.InsertKeyFrame(1f, open ? Vector3.One : small, ease);
            size.Duration = TimeSpan.FromMilliseconds(ms);
            var fade = compositor.CreateScalarKeyFrameAnimation();
            fade.InsertKeyFrame(0f, open ? 0f : solid);
            fade.InsertKeyFrame(1f, open ? solid : 0f, ease);
            fade.Duration = size.Duration;
            s.Visual.Opacity = open ? 0 : solid;
            s.Visual.StartAnimation("Scale", size);
            s.Visual.StartAnimation("Opacity", fade);
        }

        // The still picture as opaque as the window it stands in for.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Hold(float solid) { strips[0].Visual.Opacity = solid; compositor.RequestCommitAsync(); }

        // The picture dissolves into the real window under it.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void FadeOut(int ms)
        {
            var fade = compositor.CreateScalarKeyFrameAnimation();
            fade.InsertKeyFrame(1f, 0f);
            fade.Duration = TimeSpan.FromMilliseconds(ms);
            strips[0].Visual.StartAnimation("Opacity", fade);
        }

        // The genie pose at p (0 = the window in place, 1 = inside the icon): the values the strips' expressions read.
        void Pose(double p, out float bv, out float sv, out float cv)
        {
            double b = Ease(p / 0.5), slide = Clamp((p - 0.15) / 0.85);
            slide *= slide;
            bv = (float)b; sv = (float)(slide * fTravel); cv = (float)(fMouth + fBelow * (1 - slide));
        }

        void ScalePose(double p, out Vector3 o, out Vector3 z, out float alpha)
        {
            double q = Clamp(p), u = Ease(0.35 * q * q * (3 - 2 * q) + 0.65 * Math.Pow(q, 2.2));
            float x, y, sx, sy;
            alpha = 1;
            if (fStyle == "scale")
            {
                sx = (float)(1 - 0.92 * u);
                double top = fWinT + (fIconY - fWinT) * u, low = fWinT + fH + (fIconY - fWinT - fH) * u;
                sy = (float)((low - top) / fH);
                x = (float)(fCx + (fIconX - fCx) * u) - fW * sx / 2;
                y = (float)top;
                if (u > 0.9) alpha = (float)((1 - u) / 0.1);
            }
            else
            {
                sx = sy = (float)(1 - 0.06 * u);
                x = fCx - fW * sx / 2; y = fCy - fH * sy / 2;
                alpha = (float)(1 - u);
            }
            o = new Vector3(x, y, 0);
            z = new Vector3(sx, sy, 1);
        }

        // Turns the running flight around from pose pNow: a new animation from where the picture is to the icon (dir +1) or back
        // into the window (dir -1), over the time that is left. Its first keyframe is the current pose, so nothing jumps.
        public bool Retarget(double pNow, int dir, double ms)
        {
            if (compositor == null || strips.Count == 0) return false;
            float p0 = (float)Math.Max(0, Math.Min(1, pNow)), p1 = dir > 0 ? 1f : 0f;
            if (Math.Abs(p1 - p0) < 0.002f) return false;
            var linear = compositor.CreateLinearEasingFunction();
            var time = TimeSpan.FromMilliseconds(Math.Max(1, ms));
            if (fGenie)
            {
                var bend = compositor.CreateScalarKeyFrameAnimation();
                var shift = compositor.CreateScalarKeyFrameAnimation();
                var clip = compositor.CreateScalarKeyFrameAnimation();
                for (int k = 0; k <= Samples; k++)
                {
                    float t = k / (float)Samples, p = p0 + (p1 - p0) * t;
                    float bv, sv, cv; Pose(p, out bv, out sv, out cv);
                    bend.InsertKeyFrame(t, bv, linear);
                    shift.InsertKeyFrame(t, sv, linear);
                    clip.InsertKeyFrame(t, cv, linear);
                }
                bend.Duration = shift.Duration = clip.Duration = time;
                drive.StartAnimation("bend", bend);
                drive.StartAnimation("shift", shift);
                drive.StartAnimation("clip", clip);
            }
            else
            {
                Strip s = strips[0];
                var offset = compositor.CreateVector3KeyFrameAnimation();
                var scale = compositor.CreateVector3KeyFrameAnimation();
                var fade = compositor.CreateScalarKeyFrameAnimation();
                for (int k = 0; k <= Samples; k++)
                {
                    float t = k / (float)Samples, p = p0 + (p1 - p0) * t;
                    Vector3 o, z; float alpha; ScalePose(p, out o, out z, out alpha);
                    offset.InsertKeyFrame(t, o, linear);
                    scale.InsertKeyFrame(t, z, linear);
                    fade.InsertKeyFrame(t, alpha, linear);
                }
                offset.Duration = scale.Duration = fade.Duration = time;
                s.Visual.StartAnimation("Offset", offset);
                s.Visual.StartAnimation("Scale", scale);
                s.Visual.StartAnimation("Opacity", fade);
            }
            try { compositor.RequestCommitAsync(); } catch (Exception ex) { Program.Log(ex); }
            return true;
        }

        // Takes the picture off the screen and lets the copy go.
        [MethodImpl(MethodImplOptions.NoInlining)]
        public void Hide()
        {
            if (compositor == null) return;
            Cloak(true);
            root.IsVisible = false;
            foreach (string name in new[] { "bend", "shift", "clip" }) drive.StopAnimation(name);
            for (int i = 0; i <= used; i++) edges.StopAnimation("c" + i);
            for (int i = 0; i < used; i++)
            {
                Strip s = strips[i];
                s.Visual.StopAnimation("TransformMatrix");
                s.Visual.StopAnimation("Offset");
                s.Visual.StopAnimation("Scale");
                s.Visual.StopAnimation("Opacity");
                s.Brush.Surface = null;
            }
            used = 0;
        }

        public void Dispose()
        {
            try { if (target != null) ((IDisposable)target).Dispose(); } catch { }
            try { if (picture != null) ((IDisposable)picture).Dispose(); } catch { }
            try { if (compositor != null) ((IDisposable)compositor).Dispose(); } catch { }
            compositor = null;
            if (context != IntPtr.Zero) { Marshal.Release(context); context = IntPtr.Zero; }
            if (device != IntPtr.Zero) { Marshal.Release(device); device = IntPtr.Zero; }
            if (window.Handle != IntPtr.Zero) window.DestroyHandle();
        }
    }
}

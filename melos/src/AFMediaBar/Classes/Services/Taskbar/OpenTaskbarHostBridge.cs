using System.Buffers.Binary;
using System.Runtime.InteropServices;
using System.Text;
using AFMediaBar.Classes.Models;
using static AFMediaBar.Classes.Interop.NativeMethods;

namespace AFMediaBar.Classes.Services;

/// <summary>
/// 描述 OpenTaskbar 通过共享内存发布的单个显示器 Melos 槽位快照。
/// Describes a single per-monitor Melos slot snapshot published by OpenTaskbar over shared memory.
/// </summary>
public readonly record struct OpenTaskbarSlotInfo(
    IntPtr DockHwnd,
    IntPtr MonitorHandle,
    RECT DockOuterRect,
    RECT SlotRect,
    double DpiScale,
    double CornerRadiusDips,
    TaskbarEdge Edge,
    bool Visible,
    bool AutoHiding,
    bool IsDarkTheme,
    bool AnimationsEnabled,
    bool HostShuttingDown,
    string DeviceName,
    bool IsPrimaryOrFirst);

/// <summary>
/// 通过本地共享内存与窗口消息对接 OpenTaskbar 宿主的只读桥接器（无跨进程 SetParent，零冗余异常）。
/// Read-only shared-memory and window-message bridge to an OpenTaskbar host (no cross-process SetParent, zero exception spam).
/// </summary>
internal static class OpenTaskbarHostBridge
{
    internal const string MappingName = @"Local\OpenTaskbar.MelosBridge.v1";
    internal const string SlotChangedMessageName = "OpenTaskbar.MelosSlotChanged";
    internal const string DesiredExtentMessageName = "OpenTaskbar.MelosDesiredExtent";

    internal const uint ExpectedMagic = 0x4F54_4D42u; // "OTMB"
    internal const uint ExpectedVersion = 1u;
    internal const int MaxSlots = 8;
    internal const int HeaderSize = 32;
    internal const int SlotSize = 124;
    internal const int MappingSize = 1024;

    internal const uint FlagDarkTheme = 1u << 0;
    internal const uint FlagAnimationsEnabled = 1u << 1;
    internal const uint FlagHostShuttingDown = 1u << 2;

    private const uint FileMapRead = 0x0004;
    private const int DeviceNameUtf16Count = 32;

    private static readonly object MappingLock = new();
    private static IntPtr _mappingHandle;
    private static IntPtr _viewPointer;
    private static uint _lastHostPid;
    private static int _lastReportedExtentPx = -1;
    private static IntPtr _lastReportedHwnd;
    private static int _slotChangedMsg;
    private static int _desiredExtentMsg;

    [DllImport("kernel32.dll", EntryPoint = "OpenFileMappingW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr OpenFileMapping(uint desiredAccess, [MarshalAs(UnmanagedType.Bool)] bool inheritHandle, string name);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr MapViewOfFile(IntPtr fileMappingObject, uint desiredAccess, uint fileOffsetHigh, uint fileOffsetLow, nuint numberOfBytesToMap);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool UnmapViewOfFile(IntPtr baseAddress);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr handle);

    [DllImport("user32.dll", EntryPoint = "RegisterWindowMessageW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint RegisterWindowMessage(string message);

    [DllImport("user32.dll", EntryPoint = "PostMessageW", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool PostWindowMessage(IntPtr hWnd, uint msg, nuint wParam, nint lParam);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool IsWindow(IntPtr hWnd);

    internal static int SlotChangedMessageId
    {
        get
        {
            int cached = Volatile.Read(ref _slotChangedMsg);
            if (cached != 0)
                return cached;

            if (!OperatingSystem.IsWindows())
                return 0;

            cached = unchecked((int)RegisterWindowMessage(SlotChangedMessageName));
            Volatile.Write(ref _slotChangedMsg, cached);
            return cached;
        }
    }

    internal static uint DesiredExtentMessageId
    {
        get
        {
            int cached = Volatile.Read(ref _desiredExtentMsg);
            if (cached != 0)
                return unchecked((uint)cached);

            if (!OperatingSystem.IsWindows())
                return 0;

            cached = unchecked((int)RegisterWindowMessage(DesiredExtentMessageName));
            Volatile.Write(ref _desiredExtentMsg, cached);
            return unchecked((uint)cached);
        }
    }

    internal static bool TryParseSnapshot(
        ReadOnlySpan<byte> buffer,
        out uint hostPid,
        out uint flags,
        out int slotCount,
        Span<OpenTaskbarSlotInfo> destination)
    {
        hostPid = 0;
        flags = 0;
        slotCount = 0;

        if (buffer.Length < HeaderSize)
            return false;

        uint magic = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(0, 4));
        uint version = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(4, 4));
        uint genBefore = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(8, 4));
        if (magic != ExpectedMagic || version != ExpectedVersion || (genBefore & 1u) != 0)
            return false;

        hostPid = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(12, 4));
        flags = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(16, 4));
        uint rawCount = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(20, 4));
        if (rawCount > MaxSlots)
            return false;

        int requiredBytes = HeaderSize + (int)rawCount * SlotSize;
        if (buffer.Length < requiredBytes || destination.Length < (int)rawCount)
            return false;

        bool isDark = (flags & FlagDarkTheme) != 0;
        bool animationsEnabled = (flags & FlagAnimationsEnabled) != 0;
        bool shuttingDown = (flags & FlagHostShuttingDown) != 0;

        int count = (int)rawCount;
        for (int i = 0; i < count; i++)
        {
            var entry = buffer.Slice(HeaderSize + i * SlotSize, SlotSize);
            ulong dockHwndRaw = BinaryPrimitives.ReadUInt64LittleEndian(entry.Slice(0, 8));
            ulong monHandleRaw = BinaryPrimitives.ReadUInt64LittleEndian(entry.Slice(8, 8));
            var outer = new RECT
            {
                Left = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(16, 4)),
                Top = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(20, 4)),
                Right = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(24, 4)),
                Bottom = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(28, 4))
            };
            var slotRect = new RECT
            {
                Left = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(32, 4)),
                Top = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(36, 4)),
                Right = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(40, 4)),
                Bottom = BinaryPrimitives.ReadInt32LittleEndian(entry.Slice(44, 4))
            };
            uint dpiMilli = BinaryPrimitives.ReadUInt32LittleEndian(entry.Slice(48, 4));
            uint radiusMilli = BinaryPrimitives.ReadUInt32LittleEndian(entry.Slice(52, 4));
            byte edgeByte = entry[56];
            bool visible = entry[57] != 0;
            bool autoHiding = entry[58] != 0;

            var nameBytes = entry.Slice(60, DeviceNameUtf16Count * 2);
            string deviceName = DecodeUtf16Z(nameBytes);
            var edge = DecodeEdge(edgeByte);

            destination[i] = new OpenTaskbarSlotInfo(
                DockHwnd: unchecked((IntPtr)(long)dockHwndRaw),
                MonitorHandle: unchecked((IntPtr)(long)monHandleRaw),
                DockOuterRect: outer,
                SlotRect: slotRect,
                DpiScale: dpiMilli > 0 ? dpiMilli / 1000.0 : 1.0,
                CornerRadiusDips: radiusMilli / 1000.0,
                Edge: edge,
                Visible: visible && !shuttingDown,
                AutoHiding: autoHiding,
                IsDarkTheme: isDark,
                AnimationsEnabled: animationsEnabled,
                HostShuttingDown: shuttingDown,
                DeviceName: deviceName,
                IsPrimaryOrFirst: i == 0);
        }

        uint genAfter = BinaryPrimitives.ReadUInt32LittleEndian(buffer.Slice(8, 4));
        if (genAfter != genBefore || (genAfter & 1u) != 0)
            return false;

        slotCount = count;
        return true;
    }

    internal static TaskbarEdge DecodeEdge(byte edge) => edge switch
    {
        1 => TaskbarEdge.Left,
        2 => TaskbarEdge.Right,
        3 => TaskbarEdge.Top,
        _ => TaskbarEdge.Bottom
    };

    private static string DecodeUtf16Z(ReadOnlySpan<byte> utf16Bytes)
    {
        int chars = utf16Bytes.Length / 2;
        int len = 0;
        while (len < chars)
        {
            ushort unit = BinaryPrimitives.ReadUInt16LittleEndian(utf16Bytes.Slice(len * 2, 2));
            if (unit == 0)
                break;
            len++;
        }

        return len == 0 ? string.Empty : Encoding.Unicode.GetString(utf16Bytes.Slice(0, len * 2));
    }

    internal static bool TryReadAllSlots(Span<OpenTaskbarSlotInfo> destination, out int count, out uint hostPid)
    {
        count = 0;
        hostPid = 0;
        if (!OperatingSystem.IsWindows())
            return false;

        lock (MappingLock)
        {
            if (!EnsureMappedLocked())
                return false;

            byte[] copy = new byte[MappingSize];
            for (int attempt = 0; attempt < 3; attempt++)
            {
                Thread.MemoryBarrier();
                uint gen1 = unchecked((uint)Marshal.ReadInt32(_viewPointer, 8));
                Thread.MemoryBarrier();
                Marshal.Copy(_viewPointer, copy, 0, MappingSize);
                Thread.MemoryBarrier();
                uint gen2 = unchecked((uint)Marshal.ReadInt32(_viewPointer, 8));
                if (gen1 != gen2 || (gen1 & 1u) != 0)
                    continue;

                if (TryParseSnapshot(copy, out hostPid, out uint flags, out count, destination))
                {
                    if ((flags & FlagHostShuttingDown) != 0)
                    {
                        ReleaseMappingLocked();
                        count = 0;
                        return false;
                    }

                    if (_lastHostPid != 0 && hostPid != _lastHostPid)
                    {
                        _lastReportedExtentPx = -1;
                        _lastReportedHwnd = IntPtr.Zero;
                    }

                    _lastHostPid = hostPid;
                    return count > 0;
                }
            }

            // Mapping may belong to a crashed host; re-open lazily on next query.
            ReleaseMappingLocked();
            return false;
        }
    }

    internal static bool TryGetSlotForMonitor(
        string? selectedMonitorDeviceId,
        IReadOnlyList<DisplayMonitorInfo> monitors,
        out OpenTaskbarSlotInfo slot)
    {
        slot = default;
        if (!OperatingSystem.IsWindows())
            return false;

        var slots = new OpenTaskbarSlotInfo[MaxSlots];
        if (!TryReadAllSlots(slots, out int count, out _) || count <= 0)
            return false;

        string? targetDeviceName = ResolveTargetDeviceName(selectedMonitorDeviceId, monitors);
        int matchIndex = SelectSlotIndex(slots.AsSpan(0, count), targetDeviceName, IsWindow);
        if (matchIndex < 0)
            return false;

        slot = slots[matchIndex];
        return true;
    }

    internal static bool TryGetSlotByHwnd(IntPtr dockHwnd, out OpenTaskbarSlotInfo slot)
    {
        slot = default;
        if (dockHwnd == IntPtr.Zero || !OperatingSystem.IsWindows())
            return false;

        var slots = new OpenTaskbarSlotInfo[MaxSlots];
        if (!TryReadAllSlots(slots, out int count, out _))
            return false;

        for (int i = 0; i < count; i++)
        {
            if (slots[i].DockHwnd == dockHwnd && IsWindow(dockHwnd))
            {
                slot = slots[i];
                return true;
            }
        }

        return false;
    }

    internal static int SelectSlotIndex(
        ReadOnlySpan<OpenTaskbarSlotInfo> slots,
        string? targetDeviceName,
        Func<IntPtr, bool> isLiveWindow)
    {
        if (!string.IsNullOrWhiteSpace(targetDeviceName))
        {
            for (int i = 0; i < slots.Length; i++)
            {
                if (slots[i].DockHwnd != IntPtr.Zero &&
                    !slots[i].HostShuttingDown &&
                    string.Equals(slots[i].DeviceName, targetDeviceName, StringComparison.OrdinalIgnoreCase) &&
                    isLiveWindow(slots[i].DockHwnd))
                {
                    return i;
                }
            }
        }

        for (int i = 0; i < slots.Length; i++)
        {
            if (slots[i].DockHwnd != IntPtr.Zero &&
                !slots[i].HostShuttingDown &&
                isLiveWindow(slots[i].DockHwnd))
            {
                return i;
            }
        }

        return -1;
    }

    internal static void NotifyDesiredCapsuleExtent(IntPtr dockHwnd, int desiredPrimaryPixels)
    {
        if (dockHwnd == IntPtr.Zero || desiredPrimaryPixels <= 0 || !OperatingSystem.IsWindows())
            return;

        uint msg = DesiredExtentMessageId;
        if (msg == 0)
            return;

        int clamped = Math.Clamp(desiredPrimaryPixels, 80, 1200);
        if (_lastReportedHwnd == dockHwnd && Math.Abs(_lastReportedExtentPx - clamped) < 2)
            return;

        _lastReportedHwnd = dockHwnd;
        _lastReportedExtentPx = clamped;
        PostWindowMessage(dockHwnd, msg, (nuint)clamped, IntPtr.Zero);
    }

    private static string? ResolveTargetDeviceName(string? selectedMonitorDeviceId, IReadOnlyList<DisplayMonitorInfo> monitors)
    {
        if (monitors.Count == 0)
            return selectedMonitorDeviceId;

        if (!string.IsNullOrWhiteSpace(selectedMonitorDeviceId))
        {
            foreach (var monitor in monitors)
            {
                if (string.Equals(monitor.DeviceId, selectedMonitorDeviceId, StringComparison.OrdinalIgnoreCase) ||
                    string.Equals(monitor.DeviceName, selectedMonitorDeviceId, StringComparison.OrdinalIgnoreCase))
                {
                    return monitor.DeviceName;
                }
            }
        }

        foreach (var monitor in monitors)
        {
            if (monitor.IsPrimary)
                return monitor.DeviceName;
        }

        return monitors[0].DeviceName;
    }

    private static bool EnsureMappedLocked()
    {
        if (_viewPointer != IntPtr.Zero)
        {
            uint magic = unchecked((uint)Marshal.ReadInt32(_viewPointer, 0));
            uint flags = unchecked((uint)Marshal.ReadInt32(_viewPointer, 16));
            if (magic == ExpectedMagic && (flags & FlagHostShuttingDown) == 0)
                return true;

            ReleaseMappingLocked();
        }

        IntPtr handle = OpenFileMapping(FileMapRead, false, MappingName);
        if (handle == IntPtr.Zero)
            return false;

        IntPtr view = MapViewOfFile(handle, FileMapRead, 0, 0, MappingSize);
        if (view == IntPtr.Zero)
        {
            CloseHandle(handle);
            return false;
        }

        _mappingHandle = handle;
        _viewPointer = view;
        return true;
    }

    private static void ReleaseMappingLocked()
    {
        if (_viewPointer != IntPtr.Zero)
        {
            UnmapViewOfFile(_viewPointer);
            _viewPointer = IntPtr.Zero;
        }

        if (_mappingHandle != IntPtr.Zero)
        {
            CloseHandle(_mappingHandle);
            _mappingHandle = IntPtr.Zero;
        }
    }
}

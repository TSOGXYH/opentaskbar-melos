using System.Buffers.Binary;
using System.Text;
using AFMediaBar.Classes.Services;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace AFMediaBar.Layout.Tests;

/// <summary>
/// OpenTaskbar 共享内存桥接快照解析与显示器槽位匹配测试。
/// Tests for OpenTaskbar shared-memory bridge snapshot parsing and monitor slot selection.
/// </summary>
[TestClass]
public sealed class OpenTaskbarHostBridgeTests
{
    private static byte[] BuildSnapshot(
        uint magic = OpenTaskbarHostBridge.ExpectedMagic,
        uint version = OpenTaskbarHostBridge.ExpectedVersion,
        uint generation = 4,
        uint hostPid = 1234,
        uint flags = OpenTaskbarHostBridge.FlagDarkTheme | OpenTaskbarHostBridge.FlagAnimationsEnabled,
        string deviceName = @"\\.\DISPLAY1",
        ulong dockHwnd = 0x102030,
        byte edge = 0,
        bool visible = true)
    {
        var buffer = new byte[OpenTaskbarHostBridge.MappingSize];
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(0, 4), magic);
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(4, 4), version);
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(8, 4), generation);
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(12, 4), hostPid);
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(16, 4), flags);
        BinaryPrimitives.WriteUInt32LittleEndian(buffer.AsSpan(20, 4), 1);

        var entry = buffer.AsSpan(OpenTaskbarHostBridge.HeaderSize, OpenTaskbarHostBridge.SlotSize);
        BinaryPrimitives.WriteUInt64LittleEndian(entry.Slice(0, 8), dockHwnd);
        BinaryPrimitives.WriteUInt64LittleEndian(entry.Slice(8, 8), 0x44);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(16, 4), 0);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(20, 4), 1020);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(24, 4), 1920);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(28, 4), 1080);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(32, 4), 120);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(36, 4), 1024);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(40, 4), 380);
        BinaryPrimitives.WriteInt32LittleEndian(entry.Slice(44, 4), 1076);
        BinaryPrimitives.WriteUInt32LittleEndian(entry.Slice(48, 4), 1250);
        BinaryPrimitives.WriteUInt32LittleEndian(entry.Slice(52, 4), 14000);
        entry[56] = edge;
        entry[57] = visible ? (byte)1 : (byte)0;
        entry[58] = 0;

        byte[] nameBytes = Encoding.Unicode.GetBytes(deviceName);
        nameBytes.AsSpan(0, Math.Min(nameBytes.Length, 62)).CopyTo(entry.Slice(60, 64));
        return buffer;
    }

    [TestMethod]
    public void TryParseSnapshot_ValidBuffer_DecodesSlotGeometryAndFlags()
    {
        byte[] buffer = BuildSnapshot(deviceName: @"\\.\DISPLAY2", edge: 2, visible: true);
        var slots = new OpenTaskbarSlotInfo[OpenTaskbarHostBridge.MaxSlots];

        bool ok = OpenTaskbarHostBridge.TryParseSnapshot(buffer, out uint hostPid, out uint flags, out int count, slots);

        Assert.IsTrue(ok);
        Assert.AreEqual(1234u, hostPid);
        Assert.AreNotEqual(0u, flags & OpenTaskbarHostBridge.FlagDarkTheme);
        Assert.AreEqual(1, count);
        Assert.AreEqual(new IntPtr(0x102030), slots[0].DockHwnd);
        Assert.AreEqual(120, slots[0].SlotRect.Left);
        Assert.AreEqual(380, slots[0].SlotRect.Right);
        Assert.AreEqual(1.25, slots[0].DpiScale, 0.001);
        Assert.AreEqual(14.0, slots[0].CornerRadiusDips, 0.001);
        Assert.AreEqual(TaskbarEdge.Right, slots[0].Edge);
        Assert.IsTrue(slots[0].Visible);
        Assert.AreEqual(@"\\.\DISPLAY2", slots[0].DeviceName);
    }

    [TestMethod]
    public void TryParseSnapshot_OddGeneration_RejectsInFlightWrite()
    {
        byte[] buffer = BuildSnapshot(generation: 5);
        var slots = new OpenTaskbarSlotInfo[OpenTaskbarHostBridge.MaxSlots];

        Assert.IsFalse(OpenTaskbarHostBridge.TryParseSnapshot(buffer, out _, out _, out _, slots));
    }

    [TestMethod]
    public void TryParseSnapshot_ShuttingDownFlag_MarksSlotInvisible()
    {
        byte[] buffer = BuildSnapshot(flags: OpenTaskbarHostBridge.FlagHostShuttingDown, visible: true);
        var slots = new OpenTaskbarSlotInfo[OpenTaskbarHostBridge.MaxSlots];

        Assert.IsTrue(OpenTaskbarHostBridge.TryParseSnapshot(buffer, out _, out _, out int count, slots));
        Assert.AreEqual(1, count);
        Assert.IsFalse(slots[0].Visible);
        Assert.IsTrue(slots[0].HostShuttingDown);
    }

    [TestMethod]
    public void SelectSlotIndex_MatchesDeviceNameOrFallsBackToLiveWindow()
    {
        var slots = new[]
        {
            new OpenTaskbarSlotInfo(new IntPtr(10), 0, default, default, 1, 12, TaskbarEdge.Bottom, true, false, true, true, false, @"\\.\DISPLAY1", true),
            new OpenTaskbarSlotInfo(new IntPtr(20), 0, default, default, 1, 12, TaskbarEdge.Bottom, true, false, true, true, false, @"\\.\DISPLAY2", false)
        };

        Assert.AreEqual(1, OpenTaskbarHostBridge.SelectSlotIndex(slots, @"\\.\display2", _ => true));
        Assert.AreEqual(0, OpenTaskbarHostBridge.SelectSlotIndex(slots, @"\\.\DISPLAY9", hwnd => hwnd == new IntPtr(10)));
        Assert.AreEqual(-1, OpenTaskbarHostBridge.SelectSlotIndex(slots, @"\\.\DISPLAY1", _ => false));
    }
}

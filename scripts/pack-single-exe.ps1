[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BaseExe,
    [Parameter(Mandatory)][string]$PayloadDir,
    [Parameter(Mandatory)][string]$OutputExe
)

$ErrorActionPreference = 'Stop'

if (-not ('MelosSingleExePacker' -as [type])) {
    Add-Type -Language CSharp -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text;

public static class MelosSingleExePacker
{
    private const uint PayloadVersion = 1u;
    private const int MaxEntries = 10000;
    private const int MaxPathLen = 512;
    private const ulong MaxEntryBytes = 512UL * 1024UL * 1024UL;
    private const int IoChunkBytes = 64 * 1024;

    private static readonly HashSet<string> SkipCompressionExtensions = new HashSet<string>(StringComparer.OrdinalIgnoreCase)
    {
        ".mp4", ".webp", ".png", ".jpg", ".jpeg", ".gz", ".woff2", ".zip"
    };

    private static readonly uint[] CrcTable = BuildCrcTable();

    private static uint[] BuildCrcTable()
    {
        var table = new uint[256];
        for (uint i = 0; i < 256; i++)
        {
            uint c = i;
            for (int bit = 0; bit < 8; bit++)
            {
                c = (c & 1u) != 0 ? (0xEDB88320u ^ (c >> 1)) : (c >> 1);
            }
            table[i] = c;
        }
        return table;
    }

    private static uint UpdateCrc(uint crc, byte[] buffer, int count)
    {
        for (int i = 0; i < count; i++)
        {
            crc = CrcTable[(crc ^ buffer[i]) & 0xFFu] ^ (crc >> 8);
        }
        return crc;
    }

    private static void WriteHashed(Stream outStream, IncrementalHash hasher, byte[] buffer, int count)
    {
        outStream.Write(buffer, 0, count);
        hasher.AppendData(buffer, 0, count);
    }

    private static void WriteU16LE(Stream outStream, IncrementalHash hasher, ushort value)
    {
        byte[] b = new byte[2];
        b[0] = (byte)(value & 0xFF);
        b[1] = (byte)((value >> 8) & 0xFF);
        WriteHashed(outStream, hasher, b, 2);
    }

    private static void WriteU32LE(Stream outStream, IncrementalHash hasher, uint value)
    {
        byte[] b = new byte[4];
        b[0] = (byte)(value & 0xFF);
        b[1] = (byte)((value >> 8) & 0xFF);
        b[2] = (byte)((value >> 16) & 0xFF);
        b[3] = (byte)((value >> 24) & 0xFF);
        WriteHashed(outStream, hasher, b, 4);
    }

    private static void WriteU64LE(Stream outStream, IncrementalHash hasher, ulong value)
    {
        byte[] b = new byte[8];
        for (int i = 0; i < 8; i++)
        {
            b[i] = (byte)((value >> (i * 8)) & 0xFF);
        }
        WriteHashed(outStream, hasher, b, 8);
    }

    private static void WriteRawU64LE(Stream outStream, ulong value)
    {
        byte[] b = new byte[8];
        for (int i = 0; i < 8; i++)
        {
            b[i] = (byte)((value >> (i * 8)) & 0xFF);
        }
        outStream.Write(b, 0, 8);
    }

    public static void Pack(string baseExePath, string payloadDirPath, string outputExePath)
    {
        if (!File.Exists(baseExePath))
        {
            throw new FileNotFoundException("Base executable not found.", baseExePath);
        }
        string fullPayloadRoot = Path.GetFullPath(payloadDirPath).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
        if (!Directory.Exists(fullPayloadRoot))
        {
            throw new DirectoryNotFoundException("Payload directory not found: " + fullPayloadRoot);
        }
        string sentinelExe = Path.Combine(fullPayloadRoot, "AFMediaBar.exe");
        if (!File.Exists(sentinelExe))
        {
            throw new FileNotFoundException("Payload directory is missing AFMediaBar.exe.", sentinelExe);
        }

        var entries = new List<KeyValuePair<string, string>>();
        foreach (string fullPath in Directory.EnumerateFiles(fullPayloadRoot, "*", SearchOption.AllDirectories))
        {
            string relative = fullPath.Substring(fullPayloadRoot.Length + 1).Replace('\\', '/');
            entries.Add(new KeyValuePair<string, string>(relative, fullPath));
        }
        entries.Sort((a, b) => StringComparer.Ordinal.Compare(a.Key, b.Key));

        if (entries.Count == 0 || entries.Count > MaxEntries)
        {
            throw new InvalidOperationException("Invalid payload entry count: " + entries.Count);
        }

        string? outParent = Path.GetDirectoryName(Path.GetFullPath(outputExePath));
        if (!string.IsNullOrEmpty(outParent))
        {
            Directory.CreateDirectory(outParent);
        }

        byte[] buffer = new byte[IoChunkBytes];
        string tempCompressedPath = Path.GetTempFileName();
        try
        {
            ulong baseBytes;
            ulong payloadLen;
            byte[] sha256;

            using (var outStream = new FileStream(outputExePath, FileMode.Create, FileAccess.Write, FileShare.None, IoChunkBytes))
            using (var baseStream = new FileStream(baseExePath, FileMode.Open, FileAccess.Read, FileShare.Read, IoChunkBytes))
            using (var tempFs = new FileStream(tempCompressedPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, IoChunkBytes))
            using (var hasher = IncrementalHash.CreateHash(HashAlgorithmName.SHA256))
            {
                int firstRead = baseStream.Read(buffer, 0, buffer.Length);
                if (firstRead < 2 || buffer[0] != (byte)'M' || buffer[1] != (byte)'Z')
                {
                    throw new InvalidDataException("Base executable does not start with a valid MZ header.");
                }
                outStream.Write(buffer, 0, firstRead);
                int read;
                while ((read = baseStream.Read(buffer, 0, buffer.Length)) > 0)
                {
                    outStream.Write(buffer, 0, read);
                }

                ulong payloadOffset = (ulong)outStream.Position;
                baseBytes = payloadOffset;

                byte[] payloadMagic = Encoding.ASCII.GetBytes("OTMB");
                WriteHashed(outStream, hasher, payloadMagic, 4);
                WriteU32LE(outStream, hasher, PayloadVersion);
                WriteU32LE(outStream, hasher, (uint)entries.Count);

                ulong compressedTotal = 0;
                ulong uncompressedTotal = 0;

                foreach (var entry in entries)
                {
                    string relPath = entry.Key;
                    string fullPath = entry.Value;
                    byte[] pathBytes = Encoding.UTF8.GetBytes(relPath);
                    if (pathBytes.Length == 0 || pathBytes.Length > MaxPathLen)
                    {
                        throw new InvalidDataException("Invalid entry path length for: " + relPath);
                    }

                    byte compressionMode = 0;
                    ulong rawLen;
                    ulong encodedLen;
                    uint crc = 0xFFFFFFFFu;

                    using (var srcFs = new FileStream(fullPath, FileMode.Open, FileAccess.Read, FileShare.Read, IoChunkBytes))
                    {
                        rawLen = (ulong)srcFs.Length;
                        if (rawLen > MaxEntryBytes)
                        {
                            throw new InvalidDataException("Entry exceeds max size: " + relPath);
                        }

                        string ext = Path.GetExtension(relPath);
                        bool tryDeflate = rawLen > 0 && !SkipCompressionExtensions.Contains(ext);

                        if (tryDeflate)
                        {
                            tempFs.SetLength(0);
                            tempFs.Position = 0;
                            using (var deflate = new DeflateStream(tempFs, CompressionLevel.Optimal, leaveOpen: true))
                            {
                                while ((read = srcFs.Read(buffer, 0, buffer.Length)) > 0)
                                {
                                    crc = UpdateCrc(crc, buffer, read);
                                    deflate.Write(buffer, 0, read);
                                }
                            }
                            ulong candidateLen = (ulong)tempFs.Length;
                            if (candidateLen < rawLen)
                            {
                                compressionMode = 1;
                                encodedLen = candidateLen;
                            }
                            else
                            {
                                compressionMode = 0;
                                encodedLen = rawLen;
                            }
                        }
                        else
                        {
                            while ((read = srcFs.Read(buffer, 0, buffer.Length)) > 0)
                            {
                                crc = UpdateCrc(crc, buffer, read);
                            }
                            compressionMode = 0;
                            encodedLen = rawLen;
                        }

                        crc ^= 0xFFFFFFFFu;

                        WriteU16LE(outStream, hasher, (ushort)pathBytes.Length);
                        WriteHashed(outStream, hasher, pathBytes, pathBytes.Length);
                        byte[] metaHeader = new byte[4] { compressionMode, 0, 0, 0 };
                        WriteHashed(outStream, hasher, metaHeader, 4);
                        WriteU64LE(outStream, hasher, rawLen);
                        WriteU64LE(outStream, hasher, encodedLen);
                        WriteU32LE(outStream, hasher, crc);

                        if (compressionMode == 1)
                        {
                            tempFs.Position = 0;
                            while ((read = tempFs.Read(buffer, 0, buffer.Length)) > 0)
                            {
                                WriteHashed(outStream, hasher, buffer, read);
                            }
                        }
                        else if (rawLen > 0)
                        {
                            srcFs.Position = 0;
                            while ((read = srcFs.Read(buffer, 0, buffer.Length)) > 0)
                            {
                                WriteHashed(outStream, hasher, buffer, read);
                            }
                        }

                        uncompressedTotal += rawLen;
                        compressedTotal += encodedLen;
                    }
                }

                payloadLen = (ulong)outStream.Position - payloadOffset;
                sha256 = hasher.GetHashAndReset();

                WriteRawU64LE(outStream, payloadOffset);
                WriteRawU64LE(outStream, payloadLen);
                outStream.Write(sha256, 0, 32);
                byte[] trailerMagic = Encoding.ASCII.GetBytes("OTMELOS1");
                outStream.Write(trailerMagic, 0, 8);

                ulong finalBytes = (ulong)outStream.Position;
                string fingerprint = BitConverter.ToString(sha256).Replace("-", "").ToLowerInvariant();
                Console.WriteLine(
                    $"Packed {entries.Count} files into {outputExePath} | " +
                    $"base={baseBytes} B | raw={uncompressedTotal} B | data={compressedTotal} B | " +
                    $"payload={payloadLen} B | total={finalBytes} B | sha256={fingerprint}");
            }
        }
        finally
        {
            try
            {
                if (File.Exists(tempCompressedPath))
                {
                    File.Delete(tempCompressedPath);
                }
            }
            catch
            {
                // Best-effort temp cleanup.
            }
        }
    }
}
'@
}

[MelosSingleExePacker]::Pack($BaseExe, $PayloadDir, $OutputExe)

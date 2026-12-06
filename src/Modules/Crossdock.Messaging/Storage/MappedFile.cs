using System.IO.MemoryMappedFiles;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// A file mapped into memory once, at a fixed length. A writable map is created at its full (preallocated) length and is
/// never resized while mapped; to change the length, dispose the map, change the file, and map it again.
/// </summary>
internal sealed unsafe partial class MappedFile : IDisposable
{
    private readonly FileStream _stream;
    private readonly MemoryMappedFile _map;
    private readonly MemoryMappedViewAccessor _view;
    private byte* _pointer;

    private MappedFile(string path, FileStream stream, MemoryMappedFile map, MemoryMappedViewAccessor view, int length, bool writable)
    {
        Path = path;
        _stream = stream;
        _map = map;
        _view = view;
        Length = length;
        Writable = writable;
        byte* pointer = null;
        view.SafeMemoryMappedViewHandle.AcquirePointer(ref pointer);
        _pointer = pointer + view.PointerOffset;
    }

    public string Path { get; }

    public int Length { get; }

    public bool Writable { get; }

    /// <summary>The mapped bytes. Valid until <see cref="Dispose"/>.</summary>
    public Span<byte> Span => _pointer == null ? throw new ObjectDisposedException(Path) : new Span<byte>(_pointer, Length);

    /// <summary>
    /// Opens <paramref name="path"/> and maps <paramref name="length"/> bytes. A writable file is first set to exactly that
    /// length (sparse where the file system allows), so the map never extends or truncates it. A read-only map needs
    /// <paramref name="length"/> &gt; 0 and at most the file's length.
    /// </summary>
    public static MappedFile Open(string path, int length, bool writable)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(length);
        var stream = new FileStream(
            path,
            writable ? FileMode.OpenOrCreate : FileMode.Open,
            writable ? FileAccess.ReadWrite : FileAccess.Read,
            FileShare.ReadWrite | FileShare.Delete);
        try
        {
            if (writable && stream.Length != length)
            {
                if (stream.Length < length)
                    TryMakeSparse(stream.SafeFileHandle);
                stream.SetLength(length);
            }
            else if (!writable && stream.Length < length)
            {
                throw new InvalidOperationException($"{path} is {stream.Length} bytes; cannot map {length}.");
            }

            var access = writable ? MemoryMappedFileAccess.ReadWrite : MemoryMappedFileAccess.Read;
            var map = MemoryMappedFile.CreateFromFile(stream, null, writable ? length : 0, access, HandleInheritability.None, leaveOpen: true);
            try
            {
                var view = map.CreateViewAccessor(0, length, access);
                return new MappedFile(path, stream, map, view, length, writable);
            }
            catch
            {
                map.Dispose();
                throw;
            }
        }
        catch
        {
            stream.Dispose();
            throw;
        }
    }

    /// <summary>
    /// Writes the mapped pages and the file to stable storage: FlushViewOfFile + FlushFileBuffers on Windows,
    /// msync(MS_SYNC) + fsync elsewhere.
    /// </summary>
    public void Flush()
    {
        if (!Writable)
            return;
        _view.Flush();
        _stream.Flush(flushToDisk: true);
    }

    public void Dispose()
    {
        if (_pointer == null)
            return;
        _pointer = null;
        _view.SafeMemoryMappedViewHandle.ReleasePointer();
        _view.Dispose();
        _map.Dispose();
        _stream.Dispose();
    }

    /// <summary>Sets a file to a length while it is not mapped. Never call this on a mapped file.</summary>
    public static void SetFileLength(string path, long length)
    {
        using var stream = new FileStream(path, FileMode.Open, FileAccess.ReadWrite, FileShare.ReadWrite | FileShare.Delete);
        if (stream.Length < length)
            TryMakeSparse(stream.SafeFileHandle);
        stream.SetLength(length);
        stream.Flush(flushToDisk: true);
    }

    // On Linux and macOS, extending a file with ftruncate already leaves a hole. NTFS needs the sparse flag first; without it
    // the space is reserved. Best effort: other Windows file systems (FAT, some network shares) refuse, which only costs space.
    private static void TryMakeSparse(SafeFileHandle handle)
    {
        if (!OperatingSystem.IsWindows())
            return;
        _ = DeviceIoControl(handle, FsctlSetSparse, IntPtr.Zero, 0, IntPtr.Zero, 0, out _, IntPtr.Zero);
    }

    private const uint FsctlSetSparse = 0x000900C4;

    [LibraryImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool DeviceIoControl(
        SafeFileHandle device, uint ioControlCode, IntPtr inBuffer, uint inBufferSize, IntPtr outBuffer, uint outBufferSize,
        out uint bytesReturned, IntPtr overlapped);
}

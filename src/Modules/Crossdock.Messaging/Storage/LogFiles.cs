using System.Globalization;

namespace Crossdock.Messaging.Storage;

/// <summary>
/// File names in a partition log directory, Kafka style: each segment is named by its base offset, zero-padded to 20 digits.
/// <code>
/// 00000000000000000000.log        record batches
/// 00000000000000000000.index      sparse offset index
/// 00000000000000000000.timeindex  time index
/// .clean-shutdown                 present only after a clean close
/// .lock                           held open while a process has the log open
/// cleaner-offset-checkpoint       where the next compaction's dirty section starts
/// *.cleaned / *.swap / *.deleted  compaction and deletion in progress (finished or undone at open)
/// </code>
/// </summary>
internal static class LogFiles
{
    public const string LogExtension = ".log";
    public const string IndexExtension = ".index";
    public const string TimeIndexExtension = ".timeindex";
    public const string CleanedSuffix = ".cleaned";
    public const string SwapSuffix = ".swap";
    public const string DeletedSuffix = ".deleted";
    public const string CleanShutdownMarker = ".clean-shutdown";
    public const string LockFile = ".lock";
    public const string CleanerCheckpoint = "cleaner-offset-checkpoint";

    public static string Name(long baseOffset) => baseOffset.ToString("D20", CultureInfo.InvariantCulture);

    public static string LogPath(string directory, long baseOffset) => Path.Combine(directory, Name(baseOffset) + LogExtension);

    public static string IndexPath(string directory, long baseOffset) => Path.Combine(directory, Name(baseOffset) + IndexExtension);

    public static string TimeIndexPath(string directory, long baseOffset) => Path.Combine(directory, Name(baseOffset) + TimeIndexExtension);

    /// <summary>The three files of a segment.</summary>
    public static IEnumerable<string> SegmentPaths(string directory, long baseOffset) =>
        [LogPath(directory, baseOffset), IndexPath(directory, baseOffset), TimeIndexPath(directory, baseOffset)];

    /// <summary>Parses "00000000000000000042.log" (with an optional suffix such as ".swap") into 42.</summary>
    public static bool TryParseBaseOffset(string fileName, string extension, out long baseOffset)
    {
        baseOffset = 0;
        var name = Path.GetFileName(fileName);
        return name.Length == 20 + extension.Length
            && name.EndsWith(extension, StringComparison.Ordinal)
            && long.TryParse(name.AsSpan(0, 20), NumberStyles.None, CultureInfo.InvariantCulture, out baseOffset);
    }

    /// <summary>Renames a file, replacing any file already at the destination.</summary>
    public static void Rename(string from, string to)
    {
        if (File.Exists(from))
            File.Move(from, to, overwrite: true);
    }

    public static void DeleteIfExists(string path)
    {
        if (File.Exists(path))
            File.Delete(path);
    }
}

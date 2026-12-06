using System.Buffers.Text;

namespace Crossdock.Pim.Catalog;

/// <summary>
/// The opaque keyset cursor: the last item Id of the page, as 16 big-endian bytes in base64url.
/// Callers must treat it as opaque; the format may change.
/// </summary>
internal static class ItemCursor
{
    public static string Encode(Guid lastId) => Base64Url.EncodeToString(lastId.ToByteArray(bigEndian: true));

    public static bool TryDecode(string cursor, out Guid lastId)
    {
        lastId = Guid.Empty;
        Span<byte> bytes = stackalloc byte[16];
        if (string.IsNullOrEmpty(cursor) || cursor.Length != 22
            || !Base64Url.TryDecodeFromChars(cursor, bytes, out var written) || written != 16)
            return false;

        lastId = new Guid(bytes, bigEndian: true);
        return true;
    }
}

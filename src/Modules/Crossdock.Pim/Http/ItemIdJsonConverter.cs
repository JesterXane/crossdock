using System.Text.Json;
using System.Text.Json.Serialization;
using Crossdock.Pim.Contracts;

namespace Crossdock.Pim.Http;

/// <summary>
/// Writes the typed <see cref="ItemId"/> as a bare UUID string, so the HTTP API's v1 responses keep their
/// <c>"id": "&lt;uuid&gt;"</c> shape after ARCH 2 replaced <see cref="Guid"/> with <see cref="ItemId"/> in the contract
/// (decision 44). It reads the same shape, so a client that echoes a response back is understood.
/// </summary>
internal sealed class ItemIdJsonConverter : JsonConverter<ItemId>
{
    public override ItemId Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) =>
        new(reader.GetGuid());

    public override void Write(Utf8JsonWriter writer, ItemId value, JsonSerializerOptions options) =>
        writer.WriteStringValue(value.Value);
}

using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>The test host's directory ownership when a test restarts a host on the same directory.</summary>
public sealed class MessagingTestHostTests
{
    [Fact]
    public async Task The_owner_of_a_directory_refuses_to_delete_it_while_a_host_restarted_on_it_still_runs()
    {
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false });
        await host.CreateTopicAsync("t", 1);
        await host.StopAsync();
        var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { BackgroundServices = false, Reuse = host });
        await restarted.TopicAsync("t"); // its partition log is open
        var dataDirectory = restarted.DataDirectory;

        // Deleting the directory under the running host is what broke its clean close on Linux (no directory for the marker).
        await Assert.ThrowsAsync<InvalidOperationException>(async () => await host.DisposeAsync());
        Assert.True(Directory.Exists(host.ContentRoot));

        await restarted.DisposeAsync(); // closes every log cleanly: the markers are written
        Assert.NotEmpty(Directory.GetFiles(dataDirectory, LogFiles.CleanShutdownMarker, SearchOption.AllDirectories));
        await host.DisposeAsync(); // the restarted host is stopped, so the owner deletes the directory
        Assert.False(Directory.Exists(host.ContentRoot));
    }
}

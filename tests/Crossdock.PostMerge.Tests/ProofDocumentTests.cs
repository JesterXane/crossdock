namespace Crossdock.PostMerge.Tests;

public class ProofDocumentTests
{
    private const string Valid = """
        ---
        ticket: JAM-6
        title: 02. Create the .NET 10 solution with five modules
        summary: Modular monolith layout: App host, Contracts, 5 modules
        ---

        # Proof of done: JAM-6

        ## Summary
        """;

    [Fact]
    public void Parse_reads_front_matter_and_body()
    {
        var proof = ProofDocument.Parse(Valid);

        Assert.Equal("JAM-6", proof.Ticket);
        Assert.Equal("02. Create the .NET 10 solution with five modules", proof.Title);
        Assert.Equal("Modular monolith layout: App host, Contracts, 5 modules", proof.Summary);
        Assert.StartsWith("# Proof of done: JAM-6", proof.Body);
        Assert.Equal(Valid, proof.RawContent);
    }

    [Fact]
    public void Parse_rejects_missing_front_matter() =>
        Assert.Throws<FormatException>(() => ProofDocument.Parse("# Proof of done"));

    [Fact]
    public void Parse_rejects_missing_field() =>
        Assert.Throws<FormatException>(() => ProofDocument.Parse("---\nticket: JAM-1\ntitle: x\n---\n"));

    [Fact]
    public void Every_proof_document_in_the_repo_parses()
    {
        var proofs = ProofDocument.LoadAll(Path.Combine(RepoRoot.Find(), "docs", "proof"));

        Assert.NotEmpty(proofs);
        Assert.All(proofs, p => Assert.Matches(@"^JAM-\d+$", p.Ticket));
    }
}

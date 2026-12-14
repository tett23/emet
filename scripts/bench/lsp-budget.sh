#!/bin/sh
# Measure median LSP latency (ms) over 15 iterations (after 3 warmups)
# against tests/fixtures/lsp_bench_202.emet (ADR 0030). With `syntax-error`,
# the input is tests/fixtures/lsp_bench_202_syntax_error.txt, the same
# document with one syntax error on line 102 (Emet ADR 0072 A2). It is not
# named *.emet, since every *.emet under tests/ needs a record of Emet ADR 0063.
# `inlayHint` asks for the hints of the whole document; it is measured and
# recorded, but has no budget (Emet ADR 0080).
# Usage: sh scripts/bench/lsp-budget.sh didChange|semanticTokens|hover|completion|inlayHint [normal|syntax-error]
set -eu

usage() {
    printf 'usage: %s didChange|semanticTokens|hover|completion|inlayHint [normal|syntax-error]\n' "$0" >&2
    exit 2
}

[ "$#" -eq 1 ] || [ "$#" -eq 2 ] || usage
op=$1
case "$op" in
    didChange | semanticTokens | hover | completion | inlayHint) ;;
    *) usage ;;
esac
variant=${2:-normal}
case "$variant" in
    normal) fixture_name=lsp_bench_202.emet ;;
    syntax-error) fixture_name=lsp_bench_202_syntax_error.txt ;;
    *) usage ;;
esac

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
cd "$root"

fixture="$root/tests/fixtures/$fixture_name"
if [ ! -f "$fixture" ]; then
    printf 'lsp-budget: missing fixture %s\n' "$fixture" >&2
    exit 1
fi

if [ -n "${EMET_BIN:-}" ]; then
    bin=$EMET_BIN
elif [ -x "$root/target/release/emet" ]; then
    bin="$root/target/release/emet"
else
    CARGO_INCREMENTAL=0 cargo build --release --locked --bin emet >&2
    bin="$root/target/release/emet"
fi

if [ ! -x "$bin" ]; then
    printf 'lsp-budget: binary is not executable: %s\n' "$bin" >&2
    exit 1
fi

exec perl -MTime::HiRes=clock_gettime,CLOCK_MONOTONIC -MIPC::Open2=open2 -e '
use strict;
use warnings;

my ($op, $bin, $fixture) = @ARGV;

my $src;
{
    open my $fh, "<:raw", $fixture or die "open $fixture: $!\n";
    local $/;
    $src = <$fh>;
    close $fh;
}

sub json_escape {
    my ($s) = @_;
    $s =~ s/\\/\\\\/g;
    $s =~ s/"/\\"/g;
    $s =~ s/\r/\\r/g;
    $s =~ s/\n/\\n/g;
    $s =~ s/\t/\\t/g;
    return "\"$s\"";
}

sub send_frame {
    my ($wtr, $json) = @_;
    my $len = length($json);
    print {$wtr} "Content-Length: $len\r\n\r\n$json" or die "write LSP frame: $!\n";
}

sub read_frame {
    my ($rdr) = @_;
    my $len;
    while (defined(my $line = <$rdr>)) {
        $line =~ s/\r?\n$//;
        last if $line eq "" && defined $len;
        next if $line eq "";
        if ($line =~ /^Content-Length:\s*(\d+)/i) {
            $len = $1;
        }
    }
    die "unexpected EOF reading LSP headers\n" unless defined $len;
    my $buf = "";
    while (length($buf) < $len) {
        my $n = read($rdr, $buf, $len - length($buf), length($buf));
        die "unexpected EOF reading LSP body\n" unless $n;
    }
    return $buf;
}

my ($rdr, $wtr);
my $pid = open2($rdr, $wtr, $bin, "lsp", "--stdio");
binmode $rdr, ":raw";
binmode $wtr, ":raw";
$wtr->autoflush(1);

my $uri = "file://$fixture";
my $uri_json = json_escape($uri);
my $src_json = json_escape($src);

send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"processId\":null,\"rootUri\":null,\"capabilities\":{}}}");
my $init_resp = read_frame($rdr);
die "initialize failed: $init_resp\n" unless $init_resp =~ /"positionEncoding":"utf-16"/;

send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}");
send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didOpen\",\"params\":{\"textDocument\":{\"uri\":$uri_json,\"languageId\":\"emet\",\"version\":1,\"text\":$src_json}}}");
my $open_diag = read_frame($rdr);
die "didOpen missing publishDiagnostics\n" unless $open_diag =~ /publishDiagnostics/;

my $warmup = 3;
my $iters = 15;
my $total = $warmup + $iters;
my @samples_ms;
my $req_id = 10;
my $version = 2;

for my $i (0 .. $total - 1) {
    my $t0 = clock_gettime(CLOCK_MONOTONIC);
    if ($op eq "didChange") {
        my $digit = ($i % 2 == 0) ? "2" : "1";
        my $msg = "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didChange\",\"params\":{\"textDocument\":{\"uri\":$uri_json,\"version\":$version},\"contentChanges\":[{\"range\":{\"start\":{\"line\":201,\"character\":20},\"end\":{\"line\":201,\"character\":21}},\"text\":\"$digit\"}]}}";
        $version++;
        send_frame($wtr, $msg);
        my $resp = read_frame($rdr);
        die "didChange missing publishDiagnostics\n" unless $resp =~ /publishDiagnostics/;
    } elsif ($op eq "semanticTokens") {
        $req_id++;
        send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":$req_id,\"method\":\"textDocument/semanticTokens/full\",\"params\":{\"textDocument\":{\"uri\":$uri_json}}}");
        my $resp = read_frame($rdr);
        die "semanticTokens missing data\n" unless $resp =~ /"data":\[/;
    } elsif ($op eq "hover") {
        $req_id++;
        send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":$req_id,\"method\":\"textDocument/hover\",\"params\":{\"textDocument\":{\"uri\":$uri_json},\"position\":{\"line\":201,\"character\":10}}}");
        my $resp = read_frame($rdr);
        die "hover returned unexpected response: $resp\n" unless $resp =~ /"contents":/;
    } elsif ($op eq "completion") {
        $req_id++;
        send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":$req_id,\"method\":\"textDocument/completion\",\"params\":{\"textDocument\":{\"uri\":$uri_json},\"position\":{\"line\":201,\"character\":13}}}");
        my $resp = read_frame($rdr);
        die "completion missing items\n" unless $resp =~ /"items":\[/;
    } elsif ($op eq "inlayHint") {
        $req_id++;
        send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":$req_id,\"method\":\"textDocument/inlayHint\",\"params\":{\"textDocument\":{\"uri\":$uri_json},\"range\":{\"start\":{\"line\":0,\"character\":0},\"end\":{\"line\":202,\"character\":0}}}}");
        my $resp = read_frame($rdr);
        die "inlayHint missing result array\n" unless $resp =~ /"result":\[/;
    }
    my $t1 = clock_gettime(CLOCK_MONOTONIC);
    if ($i >= $warmup) {
        push @samples_ms, ($t1 - $t0) * 1000.0;
    }
}

$req_id++;
send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"id\":$req_id,\"method\":\"shutdown\",\"params\":null}");
read_frame($rdr);
send_frame($wtr, "{\"jsonrpc\":\"2.0\",\"method\":\"exit\",\"params\":null}");
close $wtr;
close $rdr;
waitpid($pid, 0);

my @sorted = sort { $a <=> $b } @samples_ms;
my $median = $sorted[int(@sorted / 2)];
printf "%.3f\n", $median;
' "$op" "$bin" "$fixture"

#!/usr/bin/env perl
# Checks a macOS executable built on Linux for what running it here cannot
# show and the Mac it was built for may not notice: the oldest macOS it
# starts on, and paths into the Nix store of the machine that built it.
#
#   check-darwin-program.pl <executable>
#
# The oldest macOS is the cross shell's MACOSX_DEPLOYMENT_TARGET (flake.nix).
# The linker that ignores it sets its own, newer one, and the app then does
# not start on a Mac older than that.
use strict;
use warnings;

my $path = shift // die "usage: check-darwin-program.pl <executable>\n";
my $want = $ENV{MACOSX_DEPLOYMENT_TARGET} // die "error: MACOSX_DEPLOYMENT_TARGET is not set\n";

open my $file, '<:raw', $path or die "error: $path: $!\n";
my $bytes = do { local $/; <$file> };

my ($magic, $commands) = unpack 'V x12 V', $bytes;
die "error: $path is not a 64-bit Mach-O executable\n" unless $magic == 0xfeedfacf;

my $oldest;
my $at = 32;
for (1 .. $commands) {
    my ($command, $size) = unpack "\@$at V V", $bytes;
    # LC_BUILD_VERSION: platform, then the oldest system as xxxx.yy.zz.
    if ($command == 0x32) {
        my $version = unpack "\@$at x12 V", $bytes;
        $oldest = sprintf '%d.%d', $version >> 16, $version >> 8 & 0xff;
    }
    $at += $size;
}
die "error: $path names no oldest macOS\n" unless defined $oldest;
die "error: $path needs macOS $oldest, not $want\n" unless $oldest eq $want;
die "error: $path refers into $1\n" if $bytes =~ m{(/nix/store/[\x21-\x7e]{1,120})};
print "$path: macOS $oldest or later\n";

# TODO

## Verify Last.fm's free API still serves user history

The import design (docs/superpowers/specs/2026-11-28-hbfm-design.md, *Import
from Last.fm*) assumes `user.getRecentTracks` and `user.getLovedTracks` are
still free to call with HiFiBerry's API key. Check with one request before
the import is planned in detail.

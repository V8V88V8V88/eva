Contents
========
* [0.5.0](#0.5.0-release)
* [0.4.1](#0.4.1-release)
* [0.4.0](#0.4.0-release)
* [0.3.1](#0.3.1-release)
* [0.3.0](#0.3.0-release)

## 0.5.0 release
* Add Kennedy search engine to default search engines
* Add Gemipedia to default search engines
* Move tab sub-structures to ui definition files and subclass as Gobjects
* Make Preferences dialog a subclass of `GtkDialog`
* Adjust spacing of widget layout to save vertical space and line up edges
* Migrate to GTK4 0.11 and libadwaita
* Add tab overview
* Add browsing history (Ctrl+H or `eva://history`), with a Clear History option
* `--private` flag disables saving history
* Fix back button landing on about:blank and skipping failed or internal pages
* Show readable Gemini and Spartan error messages, including the server's reason
* Gemini - Verify server certificates with TOFU
* Gemini - Ask before trusting a changed server certificate
* Gemini - Stop following redirects after five hops
* Gemini - Follow relative redirects
* Gemini - Fix crash on sensitive input requests
* Gemini - Load pages from servers that close the connection without TLS close_notify
* Gemini - Client certificates, scoped to a page and the pages below it or to a whole site, created only with your consent
* Gemini - Replace or remove a client certificate when a server rejects it
* Gemini - Ask before following a redirect out of Gemini
* Gemini - Refuse addresses longer than the 1024 bytes the protocol allows
* Site information popover in the address bar: verified server certificate and client identity for Gemini, a warning for unencrypted protocols
* Fall back to other resolved addresses when a connection fails
* Use the libadwaita About dialog
* Titan - upload files with an optional MIME type and token
* Fix a crash when a page loaded with the pointer over a quote or preformatted block
* Update to Rust edition 2024, GTK 4.24 and libadwaita 1.10
* New application id `com.v8v88v8v88.eva`
* Flatpak package

## 0.4.1 release
* Fixes a regression caused by the new parser. This was actually due to a
workaround for the old parser, which was inserting an empty line at the end of
every preformatted block. The workaround truncated the final character from the
block, removing the newline, but this was no longer required with the new
parser and was instead cutting off the final non-whitespace character.

## 0.4.0 release
* Gemini - Use colored icons to differentiate link types
* Gemini - Handle sensitive input requests
* Gopher - handle http[s] links
* Spartan - initial support (sans upload support)
* Spartan - support Spartan uploads
* Rewrite of gemtext parser in GemView
* Major refactor of actions handing, removing 293 total lines of code

## 0.3.1 release
* Fix issue with the wrong color being read during preferences update
* Adjust default theme

## 0.3.0 release
* Handle downloads
* Use `cargo xtask` pattern for distribution
* Simplify imports
* Save pages

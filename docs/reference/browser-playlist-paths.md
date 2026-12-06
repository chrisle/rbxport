# Browser playlist paths

For one selected collection track, the browser header's dropdown lists Collection,
that track's containing playlists, and the history sessions that played it. Folder paths distinguish playlists with
the same name; names remain literal data under interface-language translation.
The existing lookup includes ordinary and intelligent playlists and excludes
folders as membership destinations.

Choosing a path opens it in the same browser and locates the selected track,
scrolling to its first position when needed. Selection remains the existing
content-ID selection: duplicate occurrences share the highlight. Main and
secondary browsers keep independent sources, selection and navigation.

The control is disabled for no selection, multiple selections, a selected row
not resolved in the current view, and device or loose-file rows. A lookup error
is reported through the existing status log. Answers from an earlier selection,
view or library are hidden. Navigation cannot overwrite a newer selection after
a delayed answer. Nothing in this route edits a library or a playlist.

The placement and workflow follow the rekordbox 7.2.18 manual's EXPORT browser
panel, page81 item4, and the installed7.2.19 header path-combobox and selected-ID
restoration paths. The playlist lookup came first; issue 1193 adds the histories family.

## History sessions

History sessions (`rbl-index` `histories_containing`, command `track_histories`)
that contain the selected track follow the playlists, labelled
`Histories / <year> / <month> / <session>` so they read apart from `Playlists / ...`.
Year and month folders are not listed as destinations; a session that played the
track twice is listed once. Choosing one opens that session in the same browser
(the sub-browser's History tree node) and locates the selected track, scrolling
to its first occurrence. History and playlist ids can coincide, so the control
tells them apart by option kind, not by id. The information panel's Playlists
row still lists playlists only; whether it should also show histories stays with
issues 564 and 565. Nothing here edits a library.

Evidence marks:

- [OBS] The installed 7.2.19 header path-combobox has history path families
  (this document's earlier analysis of the combobox; alphatheta-docs holds only
  device-side library notes and no browser-header evidence).
- [ASSUME] The session list is ordered by path then name, and appears after the
  playlists; the order inside rekordbox's combobox is not recorded.
- [ASSUME] Month folders show their month name, as the History tree does.
- [UNKNOWN] Whether rekordbox lists a session once or once per play, whether
  the label prefix matches its text, and the iTunes and sampler families, which
  are still not added. No physical or rekordbox-binary coverage on this host.

It does not add a hover interaction or change the loop controls also mentioned
in issue825.

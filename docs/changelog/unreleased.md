# Unreleased

The installer now requires a successful database schema check before rolling back. It checks a private copy that includes committed WAL changes and leaves the installed package and service alone if the target release cannot open the copy or compatibility cannot be established.

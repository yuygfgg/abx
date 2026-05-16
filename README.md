# ABX Batch

ABX Batch is a desktop ABX tester built with Iced, cpal, and Symphonia.

## Project JSON

The formal schema is available at `examples/batch_project.schema.json`.

```json
{
  "title": "Codec Comparison",
  "default_trials": 8,
  "groups": [
    {
      "name": "Track 01",
      "a": "/absolute/path/to/reference.wav",
      "b": "/absolute/path/to/encoded.mp3",
      "trials": 8
    }
  ]
}
```

Relative paths are resolved from the JSON file directory. `trials` is optional
per group and falls back to `default_trials`.

## Audio Pipeline

- Decode each group to stereo 32-bit float PCM with Symphonia.
- Resample decoded PCM to the current output device sample rate.
- Estimate leading offset with normalized cross-correlation.
- Trim both files to the aligned overlapping region.
- Match loudness by reducing the louder file only.
- Cache all processed PCM in memory before the ABX session starts.
- Crossfade A/B/X switches over 5 ms in the cpal output callback.

## Run

```sh
cargo run --release
```

Use Quick Start for a single pair, Batch JSON for an existing project file, or
Create Project to build and save a project JSON from the GUI. Audio files,
project JSON files, and result save targets are selected with native file
dialogs.

## Shortcuts

- `A`, `B`, and `X` switch playback to the matching track.
- `R` toggles loop mode. The default loop window is the previous 10 seconds,
  and the window length can be edited in the Session panel.

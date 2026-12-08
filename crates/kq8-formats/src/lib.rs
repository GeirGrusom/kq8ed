//! Readers and writers for King's Quest: Mask of Eternity data files.
//!
//! Everything is read from the player's own install; nothing here writes
//! into the game's original archives.

pub mod bounds;
pub mod game;
pub mod image;
pub mod interior;
pub mod kqtext;
pub mod lighting;
pub mod mapimage;
pub mod model;
pub mod script;
pub mod terrain;
pub mod vol;
pub mod world;

pub use bounds::Bounds;
pub use game::{GameDir, Resource, Source, WorldFiles, WORLDS};
pub use image::{Grid, Palette, Texture};
pub use kqtext::{KqDoc, Section};
pub use terrain::Terrain;
pub use vol::{Vol, VolError};
pub use world::{PlaceSource, World, WorldObject};

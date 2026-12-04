mod archive;
mod compress;
mod decompress;
use archive::ArchiveCommand;
use compress::CompressCommand;
use decompress::DecompressCommand;
use nu_plugin::Plugin;

pub struct CompressPlugin;

impl Plugin for CompressPlugin {
    fn version(&self) -> String {
        env!("CARGO_PKG_VERSION").into()
    }

    fn commands(&self) -> Vec<Box<dyn nu_plugin::PluginCommand<Plugin = Self>>> {
        vec![
            Box::new(CompressCommand::Gzip),
            Box::new(CompressCommand::Zstd),
            Box::new(CompressCommand::Xz),
            Box::new(CompressCommand::Bzip2),
            Box::new(DecompressCommand::Gzip),
            Box::new(DecompressCommand::Zstd),
            Box::new(DecompressCommand::Xz),
            Box::new(DecompressCommand::Bzip2),
            Box::new(ArchiveCommand::FromArchive),
            Box::new(ArchiveCommand::FromTar),
            Box::new(ArchiveCommand::FromZip),
            Box::new(ArchiveCommand::ToTar),
            Box::new(ArchiveCommand::ToZip),
            Box::new(ArchiveCommand::Open),
            Box::new(ArchiveCommand::Save),
        ]
    }
}

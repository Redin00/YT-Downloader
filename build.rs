// Source - https://stackoverflow.com/a
// Posted by Fenhl, modified by community. See post 'Timeline' for change history
// Retrieved 2025-12-23, License - CC BY-SA 4.0

use {
    std::{
        env,
        io,
    },
    winresource::WindowsResource,
};

fn main() -> io::Result<()> {
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        WindowsResource::new()
            // This path can be absolute, or relative to your crate root.
            .set_icon("assets/images/icon.ico")
            .compile()?;
    }
    Ok(())
}

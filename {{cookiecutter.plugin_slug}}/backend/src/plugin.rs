//! This plugin's identity. These values must match plugin.json exactly: the Registry
//! binds routes, permissions and delegations to them.

/// Plugin ID: the publisher namespace plus the plugin slug.
pub const PLUGIN: &str = "{{ cookiecutter.plugin_id }}";
/// The one route registration in plugin.json (`registrations.routes[].id`).
pub const ROUTE: &str = "api";
/// The permission that route requires (`registrations.routes[].permission`).
pub const PERMISSION: &str = "{{ cookiecutter.plugin_id }}.use";
/// Every request path this plugin serves starts with this prefix.
pub const PREFIX: &str = "/api/v1/plugins/{{ cookiecutter.plugin_id }}";

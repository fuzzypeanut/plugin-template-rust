//! This plugin's identity. These values must match plugin.json exactly: the Registry
//! binds routes, permissions and delegations to them.

/// Plugin ID: the publisher namespace plus the plugin slug.
pub const PLUGIN: &str = "{{ cookiecutter.plugin_id }}";
/// The one route registration in plugin.json (`registrations.routes[].id`).
pub const ROUTE: &str = "api";
{%- if cookiecutter.example == "provides-service" %}
/// The route on which other applications reach this plugin (`capabilities.provided[].route` in plugin.json).
pub const RECEIVER_ROUTE: &str = "mail-receiver";
{%- endif %}
/// The permission that route requires (`registrations.routes[].permission`).
pub const PERMISSION: &str = "{{ cookiecutter.plugin_id }}.use";
/// Every request path this plugin serves starts with this prefix.
pub const PREFIX: &str = "/api/v1/plugins/{{ cookiecutter.plugin_id }}";

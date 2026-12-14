A rust server: axum/diesel/postgres

## Error diagnostics

Internal failures return a generic message and status to clients. The `x-request-id` response header can be used to find the corresponding request in the server logs. Database and upstream failures are logged using categories or status codes rather than raw error messages or response bodies. Request logs contain route patterns, not query strings or individual path parameters.

On a systemd deployment, view logs with `journalctl -u axum-api`; limit journal access and retention as appropriate. These safeguards apply to new application logs only, not logs written before deployment or logs produced by other services such as nginx.

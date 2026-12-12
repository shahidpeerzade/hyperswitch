//! Reproduces the router module path `crate::core::payments::routing` so the real
//! maintenance-window module and its unit tests compile unchanged from the read-only checkout.

pub mod core {
    pub mod payments {
        pub mod routing {
            #[path = "/app/crates/router/src/core/payments/routing/maintenance_window.rs"]
            pub mod maintenance_window;

            #[cfg(test)]
            mod tests {
                #[path = "/app/crates/router/src/core/payments/routing/tests/maintenance_window.rs"]
                mod maintenance_window;
            }
        }
    }
}

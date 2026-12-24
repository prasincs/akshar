"""Zero-dependency typed Python SDK for the `akshar serve` HTTP API.

Models in `akshar_sdk.models` are generated directly from Rust (`crates/akshar-types`)
via `schemars` and `datamodel-code-generator` so Rust remains the single source of truth.
"""

from .client import AksharApiError, AksharClient
from . import models

__all__ = ["AksharApiError", "AksharClient", "models"]

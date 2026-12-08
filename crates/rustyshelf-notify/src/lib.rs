pub mod audible;
pub mod discord;

pub use audible::{
    decode_review_text, fetch_audible_ratings_batch, fetch_audible_reviews, parse_product_rating,
    resolve_region_tld, AudibleRating, AudibleReview,
};
pub use discord::{build_book_embed, send_discord_embed, BookNotificationEvent};

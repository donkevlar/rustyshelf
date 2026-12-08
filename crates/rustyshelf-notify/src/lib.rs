pub mod apprise;
pub mod audible;
pub mod discord;
pub mod email;

pub use apprise::{
    dispatch_notification_rule, render_template, supported_notification_events, NotificationRule,
    NotificationSettings,
};
pub use audible::{
    decode_review_text, fetch_audible_ratings_batch, fetch_audible_reviews, parse_product_rating,
    resolve_region_tld, AudibleRating, AudibleReview,
};
pub use discord::{build_book_embed, send_discord_embed, BookNotificationEvent};
pub use email::{send_ebook_to_ereader, send_test_email, EmailSettings, EreaderDevice};

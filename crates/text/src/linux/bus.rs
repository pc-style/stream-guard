//! Calls to other apps over the accessibility bus.

use std::{future::Future, pin::pin, time::Instant};

use async_io::Timer;
use futures_util::future::{Either, select};
use serde::{Serialize, de::DeserializeOwned};
use zbus::{
    Connection,
    connection::Builder,
    message::{Flags, Message},
    names::OwnedUniqueName,
    zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type},
};

pub(super) const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub(super) const COLLECTION: &str = "org.a11y.atspi.Collection";
pub(super) const COMPONENT: &str = "org.a11y.atspi.Component";
pub(super) const TEXT: &str = "org.a11y.atspi.Text";

/// How AT-SPI messages name an element: the app's address on the bus, and the element's path.
pub(super) type Reference = (String, OwnedObjectPath);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Element {
    pub app: OwnedUniqueName,
    pub path: OwnedObjectPath,
}

impl Element {
    /// `None` for the null reference, which apps send when there is no such element.
    pub fn new((app, path): Reference) -> Option<Self> {
        if path.as_str() == "/org/a11y/atspi/null" {
            return None;
        }
        Some(Self {
            app: app.try_into().ok()?,
            path,
        })
    }
}

/// The app didn't give a usable answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// The app answered with an error: the element is gone, or it can't do this.
    Refused,
    /// No answer, or one that makes no sense.
    Broken,
}

impl From<zbus::Error> for Failure {
    fn from(error: zbus::Error) -> Self {
        match error {
            zbus::Error::MethodError(..) => Self::Refused,
            _ => Self::Broken,
        }
    }
}

/// The connection to the accessibility bus. Calls made at the same time are sent without waiting
/// for each other's answers, which is what makes reading a whole window fast.
pub(super) struct Bus {
    connection: Connection,
    session: Connection,
}

impl Bus {
    /// Turns on accessibility for the desktop and connects to the bus that apps then join.
    pub fn connect() -> zbus::Result<Self> {
        let (connection, session) = async_io::block_on(Self::connections())?;
        let bus = Self {
            connection,
            session,
        };
        bus.run(bus.listen())?;
        Ok(bus)
    }

    async fn connections() -> zbus::Result<(Connection, Connection)> {
        let session = Builder::session()?.build().await?;
        let status = Some("org.a11y.Bus");
        // Only `IsEnabled`. `ScreenReaderEnabled` is a saved setting that makes GNOME start its
        // screen reader, which would then talk over the user's stream.
        session
            .call_method(
                status,
                "/org/a11y/bus",
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &(
                    "org.a11y.Status",
                    "IsEnabled",
                    zbus::zvariant::Value::from(true),
                ),
            )
            .await?;
        let address: String = session
            .call_method(
                status,
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await?
            .body()
            .deserialize()?;
        // Run by `run`, on the reader's own thread, so answers don't hop between threads.
        let connection = Builder::address(address.as_str())?
            .internal_executor(false)
            .build()
            .await?;
        Ok((connection, session))
    }

    /// Registers as a listener, for as long as this connection lasts. Since at-spi2-core 2.61
    /// accessibility turns off when the last listener leaves, whoever turned it on.
    async fn listen(&self) -> zbus::Result<()> {
        // Nearly never sent, so apps have nothing more to do because of this.
        let event = "window:shade";
        let registry = Some("org.a11y.atspi.Registry");
        let answer = self
            .connection
            .call_method(
                registry,
                "/org/a11y/atspi/registry",
                registry,
                "RegisterEvent",
                &(event, [""; 0].as_slice(), ""),
            )
            .await;
        match answer {
            // Older versions want other arguments. They don't need a listener either.
            Ok(_) | Err(zbus::Error::MethodError(..)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Runs `work` and this connection together until `work` is done.
    pub fn run<T>(&self, work: impl Future<Output = T>) -> T {
        let connection = async {
            loop {
                self.connection.executor().tick().await;
            }
        };
        async_io::block_on(async {
            match select(pin!(work), pin!(connection)).await {
                Either::Left((result, _)) => result,
                Either::Right((never, _)) => never,
            }
        })
    }

    pub async fn call<R>(
        &self,
        to: &Element,
        interface: &str,
        method: &str,
        arguments: &(impl Serialize + DynamicType),
    ) -> Result<R, Failure>
    where
        R: DeserializeOwned + Type,
    {
        let answer = self
            .connection
            .call_method(Some(&to.app), &to.path, Some(interface), method, arguments)
            .await?;
        Ok(answer.body().deserialize()?)
    }

    /// Makes a call without waiting for an answer.
    pub async fn tell(
        &self,
        to: &Element,
        interface: &str,
        method: &str,
        arguments: &(impl Serialize + DynamicType),
    ) -> zbus::Result<()> {
        let message = Message::method_call(&to.path, method)?
            .destination(&to.app)?
            .interface(interface)?
            .with_flags(Flags::NoReplyExpected)?
            .build(arguments)?;
        self.connection.send(&message).await
    }

    pub async fn property<R>(&self, of: &Element, interface: &str, name: &str) -> Result<R, Failure>
    where
        R: TryFrom<OwnedValue>,
    {
        let value: OwnedValue = self
            .call(
                of,
                "org.freedesktop.DBus.Properties",
                "Get",
                &(interface, name),
            )
            .await?;
        R::try_from(value).map_err(|_| Failure::Broken)
    }

    /// Whether the app says that it doesn't have an element anymore. No answer doesn't mean that, and
    /// neither does another error.
    pub async fn has_lost(&self, element: &Element) -> bool {
        const GONE: &str = "org.freedesktop.DBus.Error.UnknownObject";
        let answer = self
            .connection
            .call_method(
                Some(&element.app),
                &element.path,
                Some(ACCESSIBLE),
                "GetRole",
                &(),
            )
            .await;
        matches!(answer, Err(zbus::Error::MethodError(name, ..)) if name.as_str() == GONE)
    }

    /// Whether GNOME Shell shows its overview, in which every window is smaller and somewhere
    /// else. Also `true` when it doesn't say.
    pub async fn shows_overview(&self) -> bool {
        let shell = "org.gnome.Shell";
        let answer = self
            .session
            .call_method(
                Some(shell),
                "/org/gnome/Shell",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(shell, "OverviewActive"),
            )
            .await;
        let shows = answer.and_then(|answer| answer.body().deserialize::<OwnedValue>());
        !shows.is_ok_and(|shows| bool::try_from(shows) == Ok(false))
    }

    /// The process that owns an address on the bus.
    pub async fn process(&self, app: &OwnedUniqueName) -> Result<u32, Failure> {
        let answer = self
            .connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &app.as_str(),
            )
            .await?;
        Ok(answer.body().deserialize()?)
    }

    /// Every app on the bus.
    pub async fn apps(&self) -> Result<Vec<Element>, Failure> {
        let answer = self
            .connection
            .call_method(
                Some("org.a11y.atspi.Registry"),
                "/org/a11y/atspi/accessible/root",
                Some(ACCESSIBLE),
                "GetChildren",
                &(),
            )
            .await?;
        let apps: Vec<Reference> = answer.body().deserialize()?;
        Ok(apps.into_iter().filter_map(Element::new).collect())
    }
}

/// The result of `work`, or `None` when it isn't done by `deadline`.
pub(super) async fn before<T>(deadline: Instant, work: impl Future<Output = T>) -> Option<T> {
    match select(pin!(work), Timer::at(deadline)).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

package tandoor.example.greeting

import org.junit.Assert.assertEquals
import org.junit.Test

class GreetingTest {
    @Test fun once() = assertEquals("Pressed once", greeting(1))
    @Test fun more() = assertEquals("Pressed 3 times", greeting(3))
}

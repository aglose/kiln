package feature;
import static org.junit.Assert.assertEquals;
import org.junit.Test;
public class FeatureTest {
    @Test public void four() { assertEquals(4, Feature.four()); }
    @Test public void one() { assertEquals(1, Feature.one()); }
}
